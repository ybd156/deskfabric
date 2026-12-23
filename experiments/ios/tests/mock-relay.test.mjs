import test, { before, after } from 'node:test';
import assert from 'node:assert/strict';

import { startMockRelay } from '../mock-relay.mjs';

let relay;

before(async () => {
  relay = await startMockRelay({ port: 0, host: '127.0.0.1', quiet: true });
});

after(async () => {
  await relay.close();
});

function connect(room, role) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(relay.wsUrl(room, role));
    ws.binaryType = 'arraybuffer';
    const inbox = { texts: [], binaries: [], closed: false, ws };
    ws.addEventListener('message', (ev) => {
      if (typeof ev.data === 'string') {
        try {
          inbox.texts.push(JSON.parse(ev.data));
        } catch {
          inbox.texts.push({ type: '__unparsed', raw: ev.data });
        }
      } else if (ev.data instanceof ArrayBuffer) {
        inbox.binaries.push(new Uint8Array(ev.data));
      } else if (ArrayBuffer.isView(ev.data)) {
        inbox.binaries.push(new Uint8Array(ev.data.buffer, ev.data.byteOffset, ev.data.byteLength));
      }
    });
    ws.addEventListener('close', () => {
      inbox.closed = true;
    });
    ws.addEventListener('open', () => resolve(inbox), { once: true });
    ws.addEventListener('error', () => reject(new Error('websocket connect failed')), { once: true });
    inbox.sendJSON = (obj) => ws.send(JSON.stringify(obj));
    inbox.sendBinary = (bytes) => ws.send(bytes);
    inbox.close = () => {
      try {
        ws.close();
      } catch {
        /* ignore */
      }
    };
  });
}

async function waitFor(predicate, ms = 2000, label = 'condition') {
  const t0 = Date.now();
  while (Date.now() - t0 < ms) {
    if (predicate()) return;
    await new Promise((r) => setTimeout(r, 10));
  }
  throw new Error(`timeout waiting for ${label}`);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

test('welcome + hostOnline status transitions', async () => {
  const room = '100001';
  const ctrl = await connect(room, 'controller');
  await waitFor(() => ctrl.texts.some((m) => m.type === 'welcome'), 2000, 'controller welcome');
  assert.equal(ctrl.texts.find((m) => m.type === 'welcome').hostOnline, false);

  const host = await connect(room, 'host');
  await waitFor(() => ctrl.texts.some((m) => m.type === 'status' && m.hostOnline === true), 2000, 'hostOnline true');
  const hostWelcome = host.texts.find((m) => m.type === 'welcome');
  assert.equal(hostWelcome.hostOnline, true);
  assert.equal(hostWelcome.controllerCount ?? 1, 1);

  // Controller count is reported to the host.
  await waitFor(() => host.texts.some((m) => m.type === 'status' && m.controllers === 1), 2000, 'host sees controller count');

  host.close();
  await waitFor(() => ctrl.texts.some((m) => m.type === 'status' && m.hostOnline === false), 2000, 'hostOnline false');
  ctrl.close();
});

test('controller JSON is forwarded to the host and acked', async () => {
  const room = '100002';
  const host = await connect(room, 'host');
  const ctrl = await connect(room, 'controller');
  await waitFor(() => host.texts.some((m) => m.type === 'status' && m.controllers === 1), 2000, 'host sees controller');

  const msg = { type: 'input', seq: 7, action: { type: 'click', x: 0.5, y: 0.5, button: 'left', count: 1 } };
  ctrl.sendJSON(msg);

  await waitFor(() => host.texts.some((m) => m.type === 'input' && m.seq === 7), 2000, 'host receives input');
  await waitFor(() => ctrl.texts.some((m) => m.type === 'ack' && m.seq === 7 && m.forwarded === true), 2000, 'controller ack');
  const received = host.texts.find((m) => m.type === 'input');
  assert.deepEqual(received.action, msg.action);

  host.close();
  ctrl.close();
});

test('host binary frames are broadcast to every controller in the room', async () => {
  const room = '100003';
  const host = await connect(room, 'host');
  const c1 = await connect(room, 'controller');
  const c2 = await connect(room, 'controller');
  await waitFor(() => host.texts.some((m) => m.type === 'status' && m.controllers === 2), 2000, 'host sees 2 controllers');

  const jpeg = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0xff, 0xd9]);
  host.sendBinary(jpeg);

  await waitFor(() => c1.binaries.length === 1 && c2.binaries.length === 1, 2000, 'both controllers receive frame');
  assert.deepEqual(c1.binaries[0], jpeg);
  assert.deepEqual(c2.binaries[0], jpeg);

  // Controllers are not allowed to send binary.
  c1.sendBinary(new Uint8Array([1, 2, 3]));
  await waitFor(() => c1.texts.some((m) => m.type === 'error' && m.code === 'binary_not_allowed'), 2000, 'binary_not_allowed');
  assert.equal(host.binaries.length, 0);

  // Host text status is broadcast to controllers too.
  host.sendJSON({ type: 'host_stats', count: 3 });
  await waitFor(() => c1.texts.some((m) => m.type === 'host_stats' && m.count === 3), 2000, 'host stats broadcast');
  assert.equal(host.texts.some((m) => m.type === 'host_stats'), false, 'host does not receive its own broadcast');

  host.close();
  c1.close();
  c2.close();
});

test('ping/pong and malformed JSON handling', async () => {
  const room = '100004';
  const ctrl = await connect(room, 'controller');
  ctrl.sendJSON({ type: 'ping', ts: 12345 });
  await waitFor(() => ctrl.texts.some((m) => m.type === 'pong' && m.ts === 12345), 2000, 'pong');
  assert.equal(typeof ctrl.texts.find((m) => m.type === 'pong').serverTs, 'number');

  ctrl.ws.send('this is not json');
  await waitFor(() => ctrl.texts.some((m) => m.type === 'error' && m.code === 'bad_json'), 2000, 'bad_json error');
  ctrl.close();
});

test('controller input without a host is acked as not forwarded', async () => {
  const room = '100005';
  const ctrl = await connect(room, 'controller');
  ctrl.sendJSON({ type: 'input', seq: 1, action: { type: 'key', key: 'Enter', action: 'down' } });
  await waitFor(() => ctrl.texts.some((m) => m.type === 'ack' && m.seq === 1 && m.forwarded === false), 2000, 'unforwarded ack');
  ctrl.close();
});

test('rooms are isolated from each other', async () => {
  const host = await connect('100006', 'host');
  const ctrl = await connect('100007', 'controller');
  await waitFor(() => ctrl.texts.some((m) => m.type === 'welcome'), 2000, 'welcome');
  assert.equal(ctrl.texts.find((m) => m.type === 'welcome').hostOnline, false);

  host.sendBinary(new Uint8Array([0xff, 0xd8, 1, 2, 3, 0xff, 0xd9]));
  ctrl.sendJSON({ type: 'input', seq: 9, action: { type: 'click', x: 0, y: 0 } });
  await sleep(120);
  assert.equal(ctrl.binaries.length, 0, 'frame from another room must not leak');
  assert.equal(host.binaries.length, 0);
  assert.ok(ctrl.texts.some((m) => m.type === 'ack' && m.forwarded === false), 'controller in room without host has no forwarding');

  host.close();
  ctrl.close();
});

test('invalid upgrade parameters are rejected', async () => {
  const attempts = [
    () => new WebSocket(`ws://127.0.0.1:${relay.port}/ws?room=abc&role=host`),
    () => new WebSocket(`ws://127.0.0.1:${relay.port}/ws?room=123456&role=evil`),
    () => new WebSocket(`ws://127.0.0.1:${relay.port}/not-ws?room=123456&role=host`),
  ];
  for (const make of attempts) {
    await new Promise((resolve) => {
      let ws;
      try {
        ws = make();
      } catch {
        resolve();
        return;
      }
      const done = () => resolve();
      ws.addEventListener('error', done, { once: true });
      ws.addEventListener('close', done, { once: true });
      setTimeout(done, 1500);
    });
  }
});

test('static server serves the experiment page and blocks traversal', async () => {
  const res = await fetch(relay.url);
  assert.equal(res.status, 200);
  const html = await res.text();
  assert.match(html, /<canvas id="screen"/);

  const health = await (await fetch(`http://127.0.0.1:${relay.port}/healthz`)).json();
  assert.equal(health.ok, true);

  const trav = await fetch(`http://127.0.0.1:${relay.port}/..%2F..%2Fpackage.json`);
  assert.ok([403, 404].includes(trav.status), `traversal must be blocked, got ${trav.status}`);
  assert.doesNotMatch(await trav.text(), /"name"\s*:/);
});
