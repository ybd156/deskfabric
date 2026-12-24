// Unit tests for clients/web/src/p2p.js — controller-side WebRTC initiator
// (PROTOCOL.md §10). Uses a fake RTCPeerConnection / DataChannel so no real
// WebRTC stack or network is needed.
import test from 'node:test';
import assert from 'node:assert/strict';
import {
  createP2P,
  shouldAttemptP2P,
  buildOfferPayload,
  buildIcePayload,
  buildFailedPayload,
  buildP2PEnvelope,
  normalizeCandidate,
  transportLabel,
  P2P_CHANNEL,
  P2P_ICE_SERVERS,
  P2P_TIMEOUT_MS,
  P2P_STATES,
} from '../src/p2p.js';

const SID = 'ses_0a1b2c3d4e5f6071';
const flush = () => new Promise((r) => setTimeout(r, 0));

class FakeDataChannel {
  constructor(label, options) {
    this.label = label;
    this.options = options;
    this.binaryType = '';
    this.closed = false;
    this.onopen = null;
    this.onclose = null;
    this.onmessage = null;
    this.onerror = null;
  }
  close() {
    this.closed = true;
  }
  emitOpen() {
    this.onopen?.({});
  }
  emitClose() {
    this.onclose?.({});
  }
  emitMessage(data) {
    this.onmessage?.({ data });
  }
}

class FakePC {
  constructor(config) {
    this.config = config;
    this.connectionState = 'new';
    this.iceConnectionState = 'new';
    this.localDescription = null;
    this.remoteDescription = null;
    this.channels = [];
    this.closed = false;
    this.addedCandidates = [];
    this.onicecandidate = null;
    this.onconnectionstatechange = null;
    this.oniceconnectionstatechange = null;
    this.ondatachannel = null;
    FakePC.last = this;
  }
  createDataChannel(label, options) {
    const dc = new FakeDataChannel(label, options);
    this.channels.push(dc);
    return dc;
  }
  async createOffer() {
    return { type: 'offer', sdp: 'v=0\r\nfake-offer' };
  }
  async setLocalDescription(desc) {
    this.localDescription = desc;
  }
  async setRemoteDescription(desc) {
    this.remoteDescription = desc;
  }
  async addIceCandidate(cand) {
    this.addedCandidates.push(cand);
  }
  close() {
    this.closed = true;
    this.connectionState = 'closed';
  }
  emitIce(candidate) {
    this.onicecandidate?.({ candidate });
  }
  emitConnectionState(s) {
    this.connectionState = s;
    this.onconnectionstatechange?.({});
  }
  emitIceConnectionState(s) {
    this.iceConnectionState = s;
    this.oniceconnectionstatechange?.({});
  }
}

function makeHarness(opts = {}) {
  const signals = [];
  const frames = [];
  const states = [];
  const timers = [];
  const p2p = createP2P({
    sendSignal: (type, payload) => signals.push({ type, payload }),
    onFrame: (buf) => frames.push(buf),
    onState: (st, detail) => states.push({ st, detail }),
    RTCPeerConnectionImpl: FakePC,
    setTimer: (fn, ms) => {
      const h = { fn, ms, cleared: false };
      timers.push(h);
      return h;
    },
    clearTimer: (h) => {
      if (h) h.cleared = true;
    },
    ...opts,
  });
  return { p2p, signals, frames, states, timers };
}

test('shouldAttemptP2P: only true when host advertises p2p AND WebRTC exists', () => {
  assert.equal(shouldAttemptP2P(null, true), false);
  assert.equal(shouldAttemptP2P({}, true), false);
  assert.equal(shouldAttemptP2P({ p2p: false }, true), false);
  assert.equal(shouldAttemptP2P({ p2p: 'true' }, true), false);
  assert.equal(shouldAttemptP2P({ p2p: 1 }, true), false);
  assert.equal(shouldAttemptP2P({ p2p: true }, false), false);
  assert.equal(shouldAttemptP2P({ p2p: true }, true), true);
  // default rtcAvailable probes globalThis.RTCPeerConnection (absent in node)
  assert.equal(shouldAttemptP2P({ p2p: true }), typeof globalThis.RTCPeerConnection === 'function');
});

test('payload builders match the PROTOCOL.md §10 wire shapes', () => {
  assert.deepEqual(buildOfferPayload(SID, 'v=0\r\nx'), {
    session_id: SID,
    sdp: { type: 'offer', sdp: 'v=0\r\nx' },
  });
  assert.deepEqual(buildOfferPayload(SID, { type: 'offer', sdp: 'v=0' }), {
    session_id: SID,
    sdp: { type: 'offer', sdp: 'v=0' },
  });
  assert.deepEqual(buildFailedPayload(SID, 'ice_failed'), { session_id: SID, reason: 'ice_failed' });
  assert.deepEqual(buildFailedPayload(SID, ''), { session_id: SID, reason: 'ice_failed' });

  // candidate: null = end-of-candidates
  assert.deepEqual(buildIcePayload(SID, null), { session_id: SID, candidate: null });
  // only the four contract fields survive (extra RTCIceCandidate props dropped)
  assert.deepEqual(
    buildIcePayload(SID, {
      candidate: 'candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host',
      sdpMid: '0',
      sdpMLineIndex: 0,
      usernameFragment: 'abcd',
      extra: 'drop-me',
      toJSON: () => ({}),
    }),
    {
      session_id: SID,
      candidate: {
        candidate: 'candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host',
        sdpMid: '0',
        sdpMLineIndex: 0,
        usernameFragment: 'abcd',
      },
    },
  );
  assert.equal(normalizeCandidate(null), null);
  assert.equal(normalizeCandidate({ candidate: '' }), null);
  // webrtc-rs sends sdpMid: "" on its ICE candidates. Browsers reject both
  // null/empty sdpMid + null sdpMLineIndex, so default the (single) m-line
  // index to 0 when neither selector is present.
  assert.deepEqual(
    normalizeCandidate({ candidate: 'candidate:1 1 udp 1 10.0.0.1 1 typ host', sdpMid: '', sdpMLineIndex: null }),
    { candidate: 'candidate:1 1 udp 1 10.0.0.1 1 typ host', sdpMid: null, sdpMLineIndex: 0, usernameFragment: null },
  );
  // A valid sdpMid is preserved as-is (no forced index override).
  assert.deepEqual(
    normalizeCandidate({ candidate: 'candidate:1 1 udp 1 10.0.0.1 1 typ host', sdpMid: '0', sdpMLineIndex: null, usernameFragment: 'u' }),
    { candidate: 'candidate:1 1 udp 1 10.0.0.1 1 typ host', sdpMid: '0', sdpMLineIndex: null, usernameFragment: 'u' },
  );

  // envelope: {type, id, session_id, payload}
  assert.deepEqual(buildP2PEnvelope('p2p.offer', SID, { session_id: SID, sdp: { type: 'offer', sdp: '' } }, 'p2p-1'), {
    type: 'p2p.offer',
    id: 'p2p-1',
    session_id: SID,
    payload: { session_id: SID, sdp: { type: 'offer', sdp: '' } },
  });
  assert.equal(P2P_CHANNEL, 'frames');
  assert.deepEqual(P2P_ICE_SERVERS.map((s) => s.urls), [
    'stun:stun.cloudflare.com:3478',
    'stun:stun.l.google.com:19302',
  ]);
  assert.equal(P2P_TIMEOUT_MS, 8000);
  assert.equal(transportLabel('connected'), 'P2P 直连');
  assert.equal(transportLabel('connecting'), 'P2P 连接中…');
  assert.equal(transportLabel('relay'), '中继');
  assert.equal(transportLabel(undefined), '中继');
});

test('no offer is sent when p2p is not advertised or WebRTC is unavailable', async () => {
  // Host caps without p2p: the app-level gate keeps start() from being called.
  const caps = { p2p: false, input: {} };
  const { p2p, signals, states } = makeHarness();
  if (shouldAttemptP2P(caps, true)) await p2p.start(SID);
  assert.equal(signals.length, 0);
  assert.equal(p2p.state(), P2P_STATES.RELAY);
  assert.equal(states.length, 0);

  // No RTCPeerConnection implementation: start() resolves false, no signals.
  const h2 = makeHarness({ RTCPeerConnectionImpl: null });
  assert.equal(await h2.p2p.start(SID), false);
  assert.equal(h2.signals.length, 0);
  assert.equal(h2.p2p.state(), P2P_STATES.RELAY);

  // Missing session id: nothing starts.
  const h3 = makeHarness();
  assert.equal(await h3.p2p.start(''), false);
  assert.equal(h3.signals.length, 0);
});

test('happy path: offer → answer → ice → DataChannel open → frames → close', async () => {
  const { p2p, signals, frames, states, timers } = makeHarness();
  assert.equal(p2p.state(), P2P_STATES.RELAY);

  const ok = await p2p.start(SID);
  assert.equal(ok, true);
  const pc = FakePC.last;
  assert.deepEqual(pc.config.iceServers, P2P_ICE_SERVERS);
  assert.equal(p2p.state(), P2P_STATES.CONNECTING);
  assert.deepEqual(states.map((s) => s.st), ['connecting']);

  // 8 s watchdog armed
  assert.equal(timers.length, 1);
  assert.equal(timers[0].ms, 8000);

  // DataChannel created exactly as contracted
  assert.equal(pc.channels.length, 1);
  const dc = pc.channels[0];
  assert.equal(dc.label, 'frames');
  assert.deepEqual(dc.options, { ordered: false, maxRetransmits: 0 });
  assert.equal(dc.binaryType, 'arraybuffer');

  // p2p.offer envelope payload
  assert.equal(signals.length, 1);
  assert.equal(signals[0].type, 'p2p.offer');
  assert.deepEqual(signals[0].payload, {
    session_id: SID,
    sdp: { type: 'offer', sdp: 'v=0\r\nfake-offer' },
  });

  // Local ICE candidate → p2p.ice; null candidate → candidate:null
  pc.emitIce({
    candidate: 'candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host',
    sdpMid: '0',
    sdpMLineIndex: 0,
    usernameFragment: 'abcd',
  });
  pc.emitIce(null);
  assert.equal(signals[1].type, 'p2p.ice');
  assert.deepEqual(signals[1].payload, {
    session_id: SID,
    candidate: {
      candidate: 'candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host',
      sdpMid: '0',
      sdpMLineIndex: 0,
      usernameFragment: 'abcd',
    },
  });
  assert.deepEqual(signals[2].payload, { session_id: SID, candidate: null });

  // ICE arriving before the answer is buffered, then flushed after SRD
  const remoteCand = {
    candidate: 'candidate:2 1 udp 2122260223 10.0.0.5 50001 typ host',
    sdpMid: '0',
    sdpMLineIndex: 0,
    usernameFragment: 'abcd',
  };
  assert.equal(
    p2p.handleSignal({ type: 'p2p.ice', session_id: SID, payload: { session_id: SID, candidate: remoteCand } }),
    true,
  );
  assert.equal(pc.addedCandidates.length, 0);

  // Answer → setRemoteDescription with the exact sdp
  assert.equal(
    p2p.handleSignal({
      type: 'p2p.answer',
      session_id: SID,
      payload: { session_id: SID, sdp: { type: 'answer', sdp: 'v=0\r\nfake-answer' } },
    }),
    true,
  );
  await flush();
  await flush();
  assert.deepEqual(pc.remoteDescription, { type: 'answer', sdp: 'v=0\r\nfake-answer' });
  assert.deepEqual(pc.addedCandidates, [remoteCand]);

  // Late/duplicate answer is ignored
  p2p.handleSignal({
    type: 'p2p.answer',
    session_id: SID,
    payload: { session_id: SID, sdp: { type: 'answer', sdp: 'v=0\r\nother' } },
  });
  await flush();
  assert.deepEqual(pc.remoteDescription, { type: 'answer', sdp: 'v=0\r\nfake-answer' });

  // ICE after SRD is applied immediately
  const cand2 = { candidate: 'candidate:3 1 udp 1 10.0.0.6 50002 typ host', sdpMid: '0', sdpMLineIndex: 0 };
  p2p.handleSignal({ type: 'p2p.ice', session_id: SID, payload: { session_id: SID, candidate: cand2 } });
  await flush();
  assert.equal(pc.addedCandidates.length, 2);
  assert.deepEqual(pc.addedCandidates[1], {
    candidate: cand2.candidate,
    sdpMid: '0',
    sdpMLineIndex: 0,
    usernameFragment: null,
  });

  // DataChannel open → connected, watchdog cleared
  dc.emitOpen();
  assert.equal(p2p.state(), P2P_STATES.CONNECTED);
  assert.equal(timers[0].cleared, true);
  assert.deepEqual(states.map((s) => s.st), ['connecting', 'connected']);

  // Frames from the DataChannel reach onFrame (ArrayBuffer / typed view)
  const buf = new Uint8Array([0x52, 0x44, 0x01, 0x01]).buffer;
  dc.emitMessage(buf);
  assert.equal(frames.length, 1);
  assert.equal(frames[0], buf);
  const view = new Uint8Array([9, 8, 7, 6, 5]);
  dc.emitMessage(view.subarray(1, 4));
  assert.equal(frames.length, 2);
  assert.deepEqual([...new Uint8Array(frames[1])], [8, 7, 6]);

  // close(): no p2p.failed, pc + dc torn down, state back to relay, idempotent
  const before = signals.length;
  p2p.close();
  p2p.close();
  assert.equal(p2p.state(), P2P_STATES.RELAY);
  assert.equal(pc.closed, true);
  assert.equal(dc.closed, true);
  assert.equal(signals.length, before);
  // handlers detached: a late dc event does nothing
  assert.equal(dc.onclose, null);
  assert.equal(p2p.handleSignal({ type: 'p2p.answer', session_id: SID, payload: {} }), true);
});

test('8 s timeout: sends p2p.failed{reason:"timeout"} and closes the peer', async () => {
  const { p2p, signals, states, timers } = makeHarness();
  await p2p.start(SID);
  const pc = FakePC.last;
  assert.equal(p2p.state(), P2P_STATES.CONNECTING);

  // Fire the watchdog (fake timer captures the callback)
  timers[0].fn();

  assert.equal(p2p.state(), P2P_STATES.RELAY);
  assert.equal(pc.closed, true);
  const failed = signals.filter((s) => s.type === 'p2p.failed');
  assert.equal(failed.length, 1);
  assert.deepEqual(failed[0].payload, { session_id: SID, reason: 'timeout' });
  assert.deepEqual(states.map((s) => s.st), ['connecting', 'relay']);
  assert.equal(states[1].detail.reason, 'timeout');

  // Late answer after fallback is ignored (peer is gone)
  p2p.handleSignal({
    type: 'p2p.answer',
    session_id: SID,
    payload: { session_id: SID, sdp: { type: 'answer', sdp: 'v=0' } },
  });
  await flush();
  assert.equal(pc.remoteDescription, null);
});

test('DataChannel close falls back: p2p.failed{reason:"dc_closed"}', async () => {
  const { p2p, signals, states } = makeHarness();
  await p2p.start(SID);
  const pc = FakePC.last;
  const dc = pc.channels[0];
  dc.emitOpen();
  assert.equal(p2p.state(), P2P_STATES.CONNECTED);

  dc.emitClose();
  assert.equal(p2p.state(), P2P_STATES.RELAY);
  assert.equal(pc.closed, true);
  const failed = signals.filter((s) => s.type === 'p2p.failed');
  assert.equal(failed.length, 1);
  assert.deepEqual(failed[0].payload, { session_id: SID, reason: 'dc_closed' });
  assert.deepEqual(states.map((s) => s.st), ['connecting', 'connected', 'relay']);
});

test('peer connection failure / disconnect → p2p.failed{reason:"ice_failed"}', async () => {
  for (const cs of ['failed', 'disconnected', 'closed']) {
    const { p2p, signals } = makeHarness();
    await p2p.start(SID);
    const pc = FakePC.last;
    pc.emitConnectionState(cs);
    assert.equal(p2p.state(), P2P_STATES.RELAY, `connectionState=${cs}`);
    assert.equal(pc.closed, true);
    const failed = signals.filter((s) => s.type === 'p2p.failed');
    assert.equal(failed.length, 1);
    assert.deepEqual(failed[0].payload, { session_id: SID, reason: 'ice_failed' });
  }
  // ICE connection state failure also triggers the fallback
  const { p2p, signals } = makeHarness();
  await p2p.start(SID);
  const pc = FakePC.last;
  pc.emitIceConnectionState('failed');
  assert.equal(p2p.state(), P2P_STATES.RELAY);
  assert.equal(signals.filter((s) => s.type === 'p2p.failed').length, 1);
});

test('remote p2p.failed: tears down without echoing p2p.failed', async () => {
  const { p2p, signals, states } = makeHarness();
  await p2p.start(SID);
  const pc = FakePC.last;
  p2p.handleSignal({
    type: 'p2p.failed',
    session_id: SID,
    payload: { session_id: SID, reason: 'ice_failed' },
  });
  assert.equal(p2p.state(), P2P_STATES.RELAY);
  assert.equal(pc.closed, true);
  assert.equal(signals.filter((s) => s.type === 'p2p.failed').length, 0);
  assert.equal(states[states.length - 1].detail.remote, true);
});

test('session closed cleanup: close() clears state; stale sessions/signals ignored', async () => {
  const { p2p, signals, frames } = makeHarness();
  await p2p.start(SID);
  const pc = FakePC.last;
  const dc = pc.channels[0];
  dc.emitOpen();

  // Signal from another session is ignored (no addIceCandidate)
  p2p.handleSignal({
    type: 'p2p.ice',
    session_id: 'ses_ffffffffffffffff',
    payload: { session_id: 'ses_ffffffffffffffff', candidate: { candidate: 'candidate:x', sdpMid: '0', sdpMLineIndex: 0 } },
  });
  assert.equal(pc.addedCandidates.length, 0);

  // Session closed → close() (idempotent), no p2p.failed emitted
  p2p.close();
  assert.equal(p2p.state(), P2P_STATES.RELAY);
  assert.equal(p2p.sessionId, '');
  assert.equal(pc.closed, true);
  assert.equal(dc.closed, true);
  assert.equal(signals.filter((s) => s.type === 'p2p.failed').length, 0);

  // Non-p2p types are not consumed
  assert.equal(p2p.handleSignal({ type: 'stream.state', session_id: SID, payload: {} }), false);
  assert.equal(p2p.handleSignal(null), false);

  // A fresh start after close works again
  assert.equal(await p2p.start(SID), true);
  assert.equal(p2p.state(), P2P_STATES.CONNECTING);
  assert.equal(frames.length, 0);
});

test('frames arriving before the channel is open are ignored', async () => {
  const { p2p, frames } = makeHarness();
  await p2p.start(SID);
  const pc = FakePC.last;
  const dc = pc.channels[0];
  dc.emitMessage(new Uint8Array([1, 2, 3]).buffer);
  assert.equal(frames.length, 0);
  dc.emitOpen();
  dc.emitMessage(new Uint8Array([4, 5, 6]).buffer);
  assert.equal(frames.length, 1);
});
