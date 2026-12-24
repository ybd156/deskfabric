// P2P transport for the web controller (PROTOCOL.md §10, v1.5).
//
// Controller-side WebRTC initiator: creates an RTCPeerConnection, opens the
// `frames` DataChannel (unordered, no retransmits) and exchanges p2p.offer /
// p2p.answer / p2p.ice / p2p.failed through the relay WebSocket. Binary
// messages on the DataChannel are §7 frames — byte-identical to the WS relay
// binary frames — so the caller feeds both into the same decoder.
//
// Pure module: every browser dependency (RTCPeerConnection, timers) is
// injectable so node --test can drive it with a fake peer connection.
// WS control/input always stays on the relay; P2P only carries video frames.

export const P2P_CHANNEL = 'frames';
export const P2P_TIMEOUT_MS = 8000;

// STUN only — no TURN: when hole punching fails we fall back to the WS relay.
export const P2P_ICE_SERVERS = Object.freeze([
  Object.freeze({ urls: 'stun:stun.cloudflare.com:3478' }),
  Object.freeze({ urls: 'stun:stun.l.google.com:19302' }),
]);

// Controller transport states:
//   relay      — no P2P attempt / failed / closed (WS relay frames are used)
//   connecting — offer sent, waiting for answer + ICE + DataChannel open
//   connected  — DataChannel open; frames arrive via onFrame
export const P2P_STATES = Object.freeze({
  RELAY: 'relay',
  CONNECTING: 'connecting',
  CONNECTED: 'connected',
});

export const P2P_FAIL_REASONS = Object.freeze(['timeout', 'ice_failed', 'dc_closed']);

/** Only start P2P when the host advertises p2p AND the browser has WebRTC. */
export function shouldAttemptP2P(capabilities, rtcAvailable) {
  const caps = capabilities && typeof capabilities === 'object' ? capabilities : null;
  if (!caps || caps.p2p !== true) return false;
  const hasRtc =
    rtcAvailable === undefined ? typeof globalThis.RTCPeerConnection === 'function' : !!rtcAvailable;
  return hasRtc;
}

/** p2p.offer payload: {session_id, sdp:{type:'offer', sdp}}. */
export function buildOfferPayload(sessionId, sdp) {
  const text = typeof sdp === 'string' ? sdp : sdp && typeof sdp.sdp === 'string' ? sdp.sdp : '';
  return { session_id: sessionId, sdp: { type: 'offer', sdp: text } };
}

/** Wire-shaped ICE candidate (only the four fields PROTOCOL.md §10 defines). */
export function normalizeCandidate(candidate) {
  if (!candidate || typeof candidate !== 'object') return null;
  const c = candidate;
  if (typeof c.candidate !== 'string' || c.candidate.length === 0) return null;
  const midRaw = c.sdpMid == null ? null : String(c.sdpMid);
  const sdpMid = midRaw === '' ? null : midRaw;
  let sdpMLineIndex = c.sdpMLineIndex == null ? null : Number(c.sdpMLineIndex);
  // Browsers throw TypeError for addIceCandidate({candidate, sdpMid: null,
  // sdpMLineIndex: null}); webrtc-rs sends an empty sdpMid. The frames
  // DataChannel is the first (and only) m-line, so default the index to 0.
  if (sdpMid === null && sdpMLineIndex === null) sdpMLineIndex = 0;
  return {
    candidate: c.candidate,
    sdpMid,
    sdpMLineIndex,
    usernameFragment: typeof c.usernameFragment === 'string' ? c.usernameFragment : null,
  };
}

/** p2p.ice payload; candidate === null means end-of-candidates. */
export function buildIcePayload(sessionId, candidate) {
  return { session_id: sessionId, candidate: normalizeCandidate(candidate) };
}

/** p2p.failed payload: {session_id, reason}. */
export function buildFailedPayload(sessionId, reason) {
  const r = typeof reason === 'string' && reason ? reason : 'ice_failed';
  return { session_id: sessionId, reason: r };
}

/** Envelope for controller → relay p2p.* messages (same shape as protocol.js). */
export function buildP2PEnvelope(type, sessionId, payload, id) {
  const m = { type };
  if (id !== undefined) m.id = id;
  m.session_id = sessionId;
  m.payload = payload === undefined ? {} : payload;
  return m;
}

/** Human-readable channel label for the HUD / status badge. */
export function transportLabel(state) {
  if (state === P2P_STATES.CONNECTED) return 'P2P 直连';
  if (state === P2P_STATES.CONNECTING) return 'P2P 连接中…';
  return '中继';
}

/**
 * Create the controller-side P2P machine.
 *
 * @param {object} opts
 * @param {(type: string, payload: object) => void} [opts.sendSignal]  send p2p.* via WS
 * @param {(buf: ArrayBuffer) => void} [opts.onFrame]                  §7 frame from the DataChannel
 * @param {(track: MediaStreamTrack) => void} [opts.onVideoTrack]      H.264 video track from the host
 * @param {(state: string, detail?: object) => void} [opts.onState]    state transitions
 * @param {Array} [opts.iceServers]
 * @param {number} [opts.timeoutMs]
 * @param {Function} [opts.RTCPeerConnectionImpl]
 * @param {(fn: Function, ms: number) => any} [opts.setTimer]
 * @param {(handle: any) => void} [opts.clearTimer]
 * @returns {{start(sessionId: string): Promise<boolean>, handleSignal(msg: object): boolean, close(): void, state(): string}}
 */
export function createP2P({
  sendSignal,
  onFrame,
  onVideoTrack,
  onState,
  iceServers,
  timeoutMs = P2P_TIMEOUT_MS,
  RTCPeerConnectionImpl,
  setTimer = (fn, ms) => setTimeout(fn, ms),
  clearTimer = (h) => clearTimeout(h),
  sessionId: initialSessionId = '',
} = {}) {
  let pc = null;
  let dc = null;
  let session = typeof initialSessionId === 'string' ? initialSessionId : '';
  let current = P2P_STATES.RELAY;
  let generation = 0;
  let timer = null;
  let answerApplied = false;
  let pendingIce = [];

  function clearTimerHandle() {
    if (timer !== null) {
      try {
        clearTimer(timer);
      } catch {
        /* ignore */
      }
      timer = null;
    }
  }

  function setState(next, detail) {
    if (next === current) return;
    current = next;
    try {
      onState?.(next, detail || null);
    } catch {
      /* listener errors must not break the transport */
    }
  }

  /** Close the peer connection + channel and detach every handler. */
  function teardown() {
    clearTimerHandle();
    answerApplied = false;
    pendingIce = [];
    const d = dc;
    const c = pc;
    dc = null;
    pc = null;
    if (d) {
      d.onopen = null;
      d.onclose = null;
      d.onmessage = null;
      d.onerror = null;
      try {
        d.close();
      } catch {
        /* ignore */
      }
    }
    if (c) {
      c.onicecandidate = null;
      c.onconnectionstatechange = null;
      c.oniceconnectionstatechange = null;
      c.ondatachannel = null;
      c.ontrack = null;
      try {
        c.close();
      } catch {
        /* ignore */
      }
    }
  }

  /** Local failure: tell the host, drop the peer, keep using the WS relay. */
  function fail(reason) {
    if (current !== P2P_STATES.CONNECTING && current !== P2P_STATES.CONNECTED) return;
    const sid = session;
    generation += 1;
    teardown();
    setState(P2P_STATES.RELAY, { reason });
    try {
      sendSignal?.('p2p.failed', buildFailedPayload(sid, reason));
    } catch {
      /* ignore */
    }
  }

  function deliverFrame(data, gen) {
    if (gen !== generation) return;
    if (data instanceof ArrayBuffer) {
      onFrame?.(data);
      return;
    }
    if (ArrayBuffer.isView(data)) {
      const copy = data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength);
      onFrame?.(copy);
      return;
    }
    if (data && typeof data.arrayBuffer === 'function') {
      data
        .arrayBuffer()
        .then((ab) => {
          if (gen === generation) onFrame?.(ab);
        })
        .catch(() => {});
    }
  }

  function flushIce(gen) {
    const queue = pendingIce.splice(0);
    let chain = Promise.resolve();
    for (const cand of queue) {
      chain = chain.then(() => {
        if (gen !== generation || !pc) return;
        try {
          return Promise.resolve(pc.addIceCandidate(cand === null ? null : cand)).catch(() => {});
        } catch {
          return undefined;
        }
      });
    }
    return chain;
  }

  /**
   * Begin a P2P attempt for `sid`. Resolves true once the offer was handed to
   * sendSignal; resolves false when WebRTC is unavailable or offer creation
   * failed. Calling it again resets any previous attempt.
   */
  async function start(sid) {
    close();
    const S = typeof sid === 'string' && sid ? sid : initialSessionId;
    if (!S) return false;
    const RTC =
      RTCPeerConnectionImpl === undefined ? globalThis.RTCPeerConnection : RTCPeerConnectionImpl;
    if (typeof RTC !== 'function') return false;
    session = S;
    const gen = ++generation;
    let conn;
    try {
      conn = new RTC({ iceServers: iceServers || P2P_ICE_SERVERS });
    } catch {
      return false;
    }
    pc = conn;
    setState(P2P_STATES.CONNECTING);

    const limit = typeof timeoutMs === 'number' && timeoutMs > 0 ? timeoutMs : P2P_TIMEOUT_MS;
    timer = setTimer(() => {
      timer = null;
      if (gen !== generation) return;
      if (current === P2P_STATES.CONNECTING) fail('timeout');
    }, limit);

    conn.onicecandidate = (ev) => {
      if (gen !== generation) return;
      const cand = ev && ev.candidate ? ev.candidate : null;
      try {
        sendSignal?.('p2p.ice', buildIcePayload(S, cand));
      } catch {
        /* ignore */
      }
    };
    const checkConnection = () => {
      if (gen !== generation) return;
      const cs = conn.connectionState;
      if (cs === 'failed' || cs === 'disconnected' || cs === 'closed') fail('ice_failed');
    };
    conn.onconnectionstatechange = checkConnection;
    conn.oniceconnectionstatechange = () => {
      if (gen !== generation) return;
      const ics = conn.iceConnectionState;
      if (ics === 'failed' || ics === 'disconnected' || ics === 'closed') fail('ice_failed');
    };

    let channel;
    try {
      channel = conn.createDataChannel(P2P_CHANNEL, { ordered: false, maxRetransmits: 0 });
    } catch {
      fail('ice_failed');
      return false;
    }
    dc = channel;
    try {
      channel.binaryType = 'arraybuffer';
    } catch {
      /* ignore */
    }
    channel.onopen = () => {
      if (gen !== generation) return;
      clearTimerHandle();
      setState(P2P_STATES.CONNECTED);
    };
    channel.onclose = () => {
      if (gen !== generation) return;
      if (current === P2P_STATES.CONNECTED || current === P2P_STATES.CONNECTING) fail('dc_closed');
    };
    channel.onmessage = (ev) => {
      if (gen !== generation) return;
      if (current !== P2P_STATES.CONNECTED) return;
      deliverFrame(ev ? ev.data : null, gen);
    };

    // Ask the host for its H.264 screen track. Browsers that do not support
    // addTransceiver (or tests using a minimal fake PC) simply stay on the
    // DataChannel JPEG path.
    if (typeof onVideoTrack === 'function' && typeof conn.addTransceiver === 'function') {
      try {
        conn.ontrack = (ev) => {
          if (gen !== generation) return;
          const track =
            ev && ev.track
              ? ev.track
              : ev && ev.streams && ev.streams[0] && typeof ev.streams[0].getVideoTracks === 'function'
                ? ev.streams[0].getVideoTracks()[0]
                : null;
          if (track) onVideoTrack(track);
        };
        conn.addTransceiver('video', { direction: 'recvonly' });
      } catch {
        /* no video transceiver: DataChannel JPEG remains the only path */
      }
    }

    try {
      const offer = await conn.createOffer();
      if (gen !== generation) return false;
      await conn.setLocalDescription(offer);
      if (gen !== generation) return false;
      const local =
        conn.localDescription && typeof conn.localDescription.sdp === 'string' && conn.localDescription.sdp
          ? conn.localDescription
          : offer;
      try {
        sendSignal?.('p2p.offer', buildOfferPayload(S, local));
      } catch {
        /* ignore */
      }
      return true;
    } catch {
      if (gen === generation) fail('ice_failed');
      return false;
    }
  }

  /**
   * Feed an inbound p2p.answer / p2p.ice / p2p.failed message (already parsed
   * from the WS text frame). Returns true when the type is a p2p.* signal.
   */
  function handleSignal(msg) {
    if (!msg || typeof msg.type !== 'string') return false;
    const type = msg.type;
    if (type !== 'p2p.answer' && type !== 'p2p.ice' && type !== 'p2p.failed') return false;
    if (current === P2P_STATES.RELAY) return true; // idle / already fallen back: consume, ignore
    const p = msg.payload && typeof msg.payload === 'object' ? msg.payload : {};
    if (msg.session_id && session && msg.session_id !== session) return true;
    if (p.session_id && session && p.session_id !== session) return true;
    const gen = generation;
    const conn = pc;

    if (type === 'p2p.answer') {
      if (current !== P2P_STATES.CONNECTING || answerApplied) return true; // late / duplicate
      const sdp = p.sdp && typeof p.sdp === 'object' ? p.sdp : null;
      if (!sdp || sdp.type !== 'answer' || typeof sdp.sdp !== 'string' || !sdp.sdp) return true;
      answerApplied = true;
      Promise.resolve()
        .then(() => {
          if (gen !== generation || !conn) return null;
          return conn.setRemoteDescription({ type: 'answer', sdp: sdp.sdp });
        })
        .then(() => {
          if (gen !== generation) return null;
          return flushIce(gen);
        })
        .catch(() => {
          if (gen === generation) fail('ice_failed');
        });
      return true;
    }

    if (type === 'p2p.ice') {
      const raw = p.candidate === undefined ? null : p.candidate;
      const cand = raw === null ? null : normalizeCandidate(raw);
      if (raw !== null && !cand) return true; // malformed candidate
      if (!answerApplied) {
        pendingIce.push(cand);
        return true;
      }
      if (gen !== generation || !conn) return true;
      try {
        Promise.resolve(conn.addIceCandidate(cand)).catch(() => {});
      } catch {
        /* ignore */
      }
      return true;
    }

    // p2p.failed: the host gave up — drop the peer, stay on the WS relay.
    const reason = typeof p.reason === 'string' && p.reason ? p.reason : 'ice_failed';
    if (current === P2P_STATES.CONNECTING || current === P2P_STATES.CONNECTED) {
      generation += 1;
      teardown();
      setState(P2P_STATES.RELAY, { reason, remote: true });
    }
    return true;
  }

  /** Idempotent teardown without signalling (session closed / WS gone). */
  function close() {
    const wasActive = current !== P2P_STATES.RELAY;
    generation += 1;
    teardown();
    session = '';
    if (wasActive) setState(P2P_STATES.RELAY, { reason: 'closed' });
  }

  return {
    start,
    handleSignal,
    close,
    state: () => current,
    get sessionId() {
      return session;
    },
  };
}
