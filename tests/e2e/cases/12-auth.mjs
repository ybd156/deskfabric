// E2E-12 鉴权与握手：REST 无/错 token；WS hello 错 token/角色/身份/platform/proto/首条非 hello/5s 超时/非法 JSON；
// token 轮换后旧 token 失效且旧连接被 close 4002
import assert from 'node:assert/strict';
import { RawWS } from '../lib/wsraw.mjs';
import {
  registerHost,
  pairController,
  connectHost,
  wsUrl,
  sleep,
} from '../lib/api.mjs';

async function wsCloseExpect(base, { payload, raw, bin, expectCode, timeoutMs = 4000, label }) {
  const ws = await RawWS.connect(wsUrl(base), { timeoutMs: 3000 });
  try {
    if (bin !== undefined) ws.sendBinary(bin);
    else if (raw !== undefined) ws.sendText(raw);
    else ws.sendJson(payload);
    const info = await ws.waitClose(timeoutMs);
    const expected = Array.isArray(expectCode) ? expectCode : [expectCode];
    assert.ok(expected.includes(info.code), `${label}: expected close ${expected.join('|')}, got ${info.code} (${info.reason}); inbox=${JSON.stringify(ws.drain().slice(0, 3))}`);
    return info;
  } finally {
    ws.destroy();
  }
}

export default [
  {
    id: 'E2E-12',
    name: 'auth-handshake',
    title: 'REST/WS 鉴权失败路径 + 角色/身份/platform/proto 校验 + token 轮换失效（close 4002/4001/4005/4003）',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-12', platform: 'windows' });
      const other = await registerHost(api, { name: 'PC-12b', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-12', platform: 'web' });

      // --- REST auth ---
      const r1 = await api.req('GET', '/api/v1/host/pairings');
      assert.equal(r1.status, 401, r1.text);
      assert.equal(r1.json.error.code, 'AUTH_REQUIRED');
      const r2 = await api.req('GET', '/api/v1/host/pairings', { token: 'rdt_' + 'A'.repeat(43) });
      assert.equal(r2.status, 401, r2.text);
      assert.equal(r2.json.error.code, 'AUTH_FAILED');
      // controller token on a host endpoint must not be accepted
      const r3 = await api.req('GET', '/api/v1/host/pairings', { token: ctl.token });
      assert.ok([401, 403].includes(r3.status), `controller token on host endpoint → ${r3.status}`);
      assert.ok(['AUTH_FAILED', 'FORBIDDEN'].includes(r3.json.error.code), r3.text);
      // malformed JSON body
      const r4 = await api.req('POST', '/api/v1/devices/register', { body: '{not json', headers: { 'Content-Type': 'application/json' } });
      assert.equal(r4.status, 400, r4.text);
      assert.equal(r4.json.error.code, 'INVALID_REQUEST');

      const hello = (over = {}) => ({
        type: 'hello',
        id: 'h-bad',
        payload: {
          proto: 1,
          role: 'host',
          device_id: host.device_id,
          token: host.token,
          client: { name: host.name, platform: 'windows', version: '0.1.0' },
          ...over,
        },
      });

      // --- WS hello failures ---
      await wsCloseExpect(base, { payload: hello({ token: 'rdt_' + 'B'.repeat(43) }), expectCode: 4002, label: 'wrong token' });
      await wsCloseExpect(base, { payload: hello({ token: '' }), expectCode: 4002, label: 'empty token' });
      await wsCloseExpect(base, { payload: hello({ device_id: other.device_id }), expectCode: 4002, label: 'device_id mismatch' });
      // host token used with controller role
      await wsCloseExpect(base, {
        payload: { type: 'hello', id: 'h-bad', payload: { proto: 1, role: 'controller', controller_id: ctl.controller_id, token: host.token, client: { name: 'x', platform: 'web', version: '0.1.0' } } },
        expectCode: 4002,
        label: 'host token as controller',
      });
      // host hello carrying controller_id: PROTOCOL §5.1 only states host hello uses device_id and
      // "不带 controller_id" — it does not mandate rejection, so either behaviour is accepted here;
      // what must never happen is authenticating as the controller identity.
      {
        const ws = await RawWS.connect(wsUrl(base), { timeoutMs: 3000 });
        try {
          ws.sendJson({
            type: 'hello',
            id: 'h-extra',
            payload: { proto: 1, role: 'host', device_id: host.device_id, controller_id: ctl.controller_id, token: host.token, client: { name: 'x', platform: 'windows', version: '0.1.0' } },
          });
          const first = await ws.waitFor((m) => m.kind === 'close' || (m.kind === 'text' && m.data.includes('hello.ok')), {
            timeoutMs: 3000,
            label: 'host hello with extra controller_id',
          });
          if (first.kind === 'close') {
            assert.equal(first.code, 4002, `host hello with controller_id: unexpected close ${first.code}`);
          } else {
            const j = JSON.parse(first.data.toString('utf8'));
            assert.equal(j.payload.role, 'host');
            assert.equal(j.payload.device_id, host.device_id);
            assert.equal(j.payload.controller_id, undefined, 'host hello.ok must report device_id, not controller_id');
          }
        } finally {
          ws.destroy();
        }
      }
      // platform mismatch with registration
      await wsCloseExpect(base, { payload: hello({ client: { name: host.name, platform: 'android_phone', version: '0.1.0' } }), expectCode: 4002, label: 'host platform mismatch' });
      // unsupported proto
      await wsCloseExpect(base, { payload: hello({ proto: 2 }), expectCode: 4005, label: 'proto=2' });
      // first message is not hello
      await wsCloseExpect(base, { payload: { type: 'ping', id: 'p-1', payload: { echo: 1 } }, expectCode: 4001, label: 'first msg not hello' });
      // malformed JSON as first message
      await wsCloseExpect(base, { raw: '{oops', expectCode: 4003, label: 'malformed JSON first frame' });
      // PROTOCOL v1.2 §2.2/§5.1/§10.1 first-message decision order:
      //  ① non-text first frame → 4001; ② text >64KiB → 4001;
      //  ③ invalid envelope (bad JSON, `{}` without type) → 4003; ④ valid envelope but type≠hello → 4001;
      //  ⑤ no hello within 5 s → 4001.
      await wsCloseExpect(base, { bin: Buffer.from([0x52, 0x44, 0x01, 0x01]), expectCode: 4001, label: 'binary first frame' });
      await wsCloseExpect(base, { raw: '{}', expectCode: 4003, label: 'empty object first frame (invalid envelope)' });
      await wsCloseExpect(base, { payload: { type: 'register', id: 'r-1', payload: {} }, expectCode: 4001, label: 'valid envelope, type!=hello' });

      // --- token rotation ---
      const live = track(await connectHost(base, host));
      const rot = await api.rotate(host.token);
      assert.equal(rot.status, 200, rot.text);
      assert.match(rot.json.device_token, /^rdt_[A-Za-z0-9_-]{43}$/);
      assert.notEqual(rot.json.device_token, host.token);
      const oldClosed = await live.waitClose(3000);
      assert.equal(oldClosed.code, 4002, `old WS must be closed 4002, got ${oldClosed.code}`);
      // old token cannot hello
      await wsCloseExpect(base, { payload: hello(), expectCode: 4002, label: 'rotated old token' });
      // new token works
      const fresh = await connectHost(base, { ...host, token: rot.json.device_token });
      assert.equal(fresh.hello.payload.role, 'host');
      track(fresh);
      // restore token for nothing else (case ends)
      await sleep(30);

      // --- 5s hello timeout (last, slowest) ---
      const silent = await RawWS.connect(wsUrl(base), { timeoutMs: 3000 });
      try {
        const info = await silent.waitClose(8000);
        assert.equal(info.code, 4001, `silent connection should be closed 4001, got ${info.code}`);
      } finally {
        silent.destroy();
      }
    },
    timeoutMs: 30000,
  },
];
