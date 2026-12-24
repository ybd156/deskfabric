// Thin WebSocket client for the relay: hello handshake, text/binary demux,
// close reporting. Browser-only; no protocol policy lives here (that's app.js
// + state.js). Text frames are parsed via parseServerMessage (strict JSON).

import { parseServerMessage } from './protocol.js?v=20261224b';

export function createRelayClient({
  url,
  hello,
  helloTimeoutMs = 5000,
  onOpen,
  onHello,
  onMessage,
  onBinary,
  onClose,
  WebSocketImpl = globalThis.WebSocket,
  setTimer = (fn, ms) => setTimeout(fn, ms),
  clearTimer = (h) => clearTimeout(h),
} = {}) {
  let sock = null;
  let link = 'idle'; // idle | connecting | authenticating | ready | closed
  let helloTimer = null;
  let generation = 0;
  let closedByUs = false;

  function cleanup() {
    if (helloTimer !== null) {
      clearTimer(helloTimer);
      helloTimer = null;
    }
  }

  function start() {
    if (sock) return;
    if (typeof WebSocketImpl !== 'function') {
      link = 'closed';
      onClose?.({ code: 1006, reason: 'websocket unavailable', local: false });
      return;
    }
    closedByUs = false;
    link = 'connecting';
    const gen = ++generation;
    let s;
    try {
      s = new WebSocketImpl(url);
    } catch {
      link = 'closed';
      onClose?.({ code: 1006, reason: 'connect failed', local: false });
      return;
    }
    sock = s;
    try {
      s.binaryType = 'arraybuffer';
    } catch {
      /* ignore */
    }
    s.onopen = () => {
      if (gen !== generation) return;
      link = 'authenticating';
      try {
        s.send(JSON.stringify(hello));
      } catch {
        /* close handler will fire */
      }
      onOpen?.();
      helloTimer = setTimer(() => {
        if (gen !== generation) return;
        try {
          s.close(4000, 'hello timeout');
        } catch {
          /* ignore */
        }
      }, helloTimeoutMs);
    };
    s.onmessage = (ev) => {
      if (gen !== generation) return;
      const data = ev ? ev.data : null;
      if (typeof data === 'string') {
        const r = parseServerMessage(data);
        if (!r.ok) {
          onMessage?.({ type: '__invalid__', payload: { error: r.error } });
          return;
        }
        if (r.msg.type === 'hello.ok') {
          link = 'ready';
          cleanup();
          onHello?.(r.msg);
        }
        onMessage?.(r.msg);
      } else if (data instanceof ArrayBuffer) {
        if (link === 'ready') onBinary?.(new Uint8Array(data));
      } else if (data && typeof data.arrayBuffer === 'function') {
        data.arrayBuffer().then((ab) => {
          if (gen === generation && link === 'ready') onBinary?.(new Uint8Array(ab));
        });
      }
    };
    s.onerror = () => {
      /* onclose always follows; nothing to do */
    };
    s.onclose = (ev) => {
      if (gen !== generation) return;
      cleanup();
      link = 'closed';
      sock = null;
      onClose?.({ code: ev && typeof ev.code === 'number' ? ev.code : 1006, reason: (ev && ev.reason) || '', local: closedByUs });
    };
  }

  return {
    start,
    get link() {
      return link;
    },
    get ready() {
      return link === 'ready';
    },
    /** Send a JSON message. Returns false when the socket is not open. */
    send(msg) {
      if (!sock || (sock.readyState !== 1 && sock.readyState !== 'open')) return false;
      try {
        sock.send(JSON.stringify(msg));
        return true;
      } catch {
        return false;
      }
    },
    /** Send a text frame without JSON (used before close on pagehide). */
    sendNow(msg) {
      return this.send(msg);
    },
    /** Graceful close (waits for the peer's close). */
    close(code = 1000, reason = '') {
      closedByUs = true;
      if (!sock) return;
      try {
        sock.close(code, reason);
      } catch {
        /* ignore */
      }
    },
    /** Immediate teardown: drop handlers so no callbacks fire after this. */
    destroy() {
      generation += 1;
      cleanup();
      closedByUs = true;
      const s = sock;
      sock = null;
      link = 'closed';
      if (s) {
        s.onopen = s.onmessage = s.onerror = s.onclose = null;
        try {
          s.close(1000, 'bye');
        } catch {
          /* ignore */
        }
      }
    },
  };
}
