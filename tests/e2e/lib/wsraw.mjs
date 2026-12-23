// Minimal RFC 6455 WebSocket client (no dependencies) for black-box relay E2E.
// Gives the harness exact control over frame sizes, close codes and ordering
// that higher-level WebSocket implementations hide.
import net from 'node:net';
import crypto from 'node:crypto';
import { EventEmitter } from 'node:events';

const OP_CONT = 0x0;
const OP_TEXT = 0x1;
const OP_BIN = 0x2;
const OP_CLOSE = 0x8;
const OP_PING = 0x9;
const OP_PONG = 0xa;

function encodeFrame(opcode, payload) {
  const len = payload.length;
  let header;
  if (len < 126) {
    header = Buffer.alloc(6);
    header[1] = 0x80 | len;
  } else if (len < 65536) {
    header = Buffer.alloc(8);
    header[1] = 0x80 | 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(14);
    header[1] = 0x80 | 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  header[0] = 0x80 | opcode; // FIN
  const mask = crypto.randomBytes(4);
  mask.copy(header, header.length - 4);
  const masked = Buffer.allocUnsafe(len);
  for (let i = 0; i < len; i++) masked[i] = payload[i] ^ mask[i & 3];
  return Buffer.concat([header, masked]);
}

export function summarizeMessage(m) {
  if (!m) return String(m);
  if (m.kind === 'text') {
    const s = m.data.toString('utf8');
    return `text(${m.data.length}B):${s.length > 220 ? s.slice(0, 220) + '…' : s}`;
  }
  if (m.kind === 'binary') return `binary(${m.data.length}B)`;
  if (m.kind === 'close') return `close(${m.code}${m.reason ? ' ' + m.reason : ''})`;
  return `${m.kind}`;
}

export class RawWS extends EventEmitter {
  constructor(url, opts = {}) {
    super();
    this.url = url;
    this.opts = opts;
    this.inbox = []; // received messages not yet consumed
    this.waiters = [];
    this.closeInfo = null; // {code, reason, by:'server'|'client'|'socket'}
    this.socket = null;
    this._buf = Buffer.alloc(0);
    this._frag = null; // {opcode, chunks}
    this._closeSent = false;
    this._upgraded = false;
  }

  static connect(url, opts = {}) {
    const ws = new RawWS(url, opts);
    return ws._connect(opts).then(() => ws);
  }

  _connect(opts) {
    const timeoutMs = opts.timeoutMs ?? 5000;
    const u = new URL(this.url);
    const port = Number(u.port || 80);
    const host = u.hostname;
    const path = u.pathname + u.search;
    const headers = {
      Host: `${host}:${port}`,
      Upgrade: 'websocket',
      Connection: 'Upgrade',
      'Sec-WebSocket-Key': crypto.randomBytes(16).toString('base64'),
      'Sec-WebSocket-Version': '13',
      ...(opts.headers || {}),
    };
    return new Promise((resolve, reject) => {
      let settled = false;
      const sock = net.connect({ host, port });
      this.socket = sock;
      const timer = setTimeout(() => {
        if (!settled) {
          settled = true;
          sock.destroy();
          reject(new Error(`ws handshake timeout after ${timeoutMs}ms (${this.url})`));
        }
      }, timeoutMs);

      let head = Buffer.alloc(0);
      const onData = (chunk) => {
        if (!this._upgraded) {
          head = Buffer.concat([head, chunk]);
          const idx = head.indexOf('\r\n\r\n');
          if (idx < 0) return;
          const text = head.subarray(0, idx).toString('latin1');
          const rest = head.subarray(idx + 4);
          head = Buffer.alloc(0);
          const lines = text.split('\r\n');
          const status = lines[0] || '';
          this.httpStatus = Number((status.match(/^HTTP\/1\.1 (\d{3})/) || [])[1] || 0);
          this.httpHead = text;
          if (this.httpStatus !== 101) {
            settled = true;
            clearTimeout(timer);
            sock.destroy();
            const err = new Error(`ws upgrade rejected: ${status}`);
            err.httpStatus = this.httpStatus;
            err.httpHead = text;
            reject(err);
            return;
          }
          this._upgraded = true;
          settled = true;
          clearTimeout(timer);
          resolve();
          if (rest.length) this._onBytes(rest);
          return;
        }
        this._onBytes(chunk);
      };
      sock.on('data', onData);
      sock.on('error', (err) => {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          reject(err);
        } else {
          this._finalizeClose({ code: null, reason: 'socket error: ' + err.message, by: 'socket' });
        }
      });
      sock.on('close', () => {
        this._finalizeClose({ code: null, reason: 'tcp closed', by: 'socket' });
      });
      const req =
        `GET ${path} HTTP/1.1\r\n` +
        Object.entries(headers)
          .map(([k, v]) => `${k}: ${v}`)
          .join('\r\n') +
        '\r\n\r\n';
      sock.write(req);
    });
  }

  _onBytes(chunk) {
    this._buf = Buffer.concat([this._buf, chunk]);
    for (;;) {
      if (this._buf.length < 2) return;
      const b0 = this._buf[0];
      const b1 = this._buf[1];
      const fin = (b0 & 0x80) !== 0;
      const opcode = b0 & 0x0f;
      const masked = (b1 & 0x80) !== 0;
      let len = b1 & 0x7f;
      let off = 2;
      if (len === 126) {
        if (this._buf.length < 4) return;
        len = this._buf.readUInt16BE(2);
        off = 4;
      } else if (len === 127) {
        if (this._buf.length < 10) return;
        len = Number(this._buf.readBigUInt64BE(2));
        off = 10;
      }
      let maskKey = null;
      if (masked) {
        if (this._buf.length < off + 4) return;
        maskKey = this._buf.subarray(off, off + 4);
        off += 4;
      }
      if (this._buf.length < off + len) return;
      let payload = this._buf.subarray(off, off + len);
      if (maskKey) {
        payload = Buffer.from(payload);
        for (let i = 0; i < payload.length; i++) payload[i] ^= maskKey[i & 3];
      }
      this._buf = this._buf.subarray(off + len);
      this._handleFrame(fin, opcode, payload);
    }
  }

  _handleFrame(fin, opcode, payload) {
    if (opcode === OP_PING) {
      this._sendFrame(OP_PONG, payload);
      this._emitMessage({ kind: 'ping', data: payload });
      return;
    }
    if (opcode === OP_PONG) {
      this._emitMessage({ kind: 'pong', data: payload });
      return;
    }
    if (opcode === OP_CLOSE) {
      let code = 1005;
      let reason = '';
      if (payload.length >= 2) {
        code = payload.readUInt16BE(0);
        reason = payload.subarray(2).toString('utf8');
      }
      if (!this._closeSent) {
        this._closeSent = true;
        try {
          this._sendFrame(OP_CLOSE, payload.subarray(0, 2));
        } catch {}
      }
      this._finalizeClose({ code, reason, by: 'server' });
      try {
        this.socket.end();
      } catch {}
      return;
    }
    if (opcode === OP_CONT) {
      if (this._frag) {
        this._frag.chunks.push(payload);
        if (fin) {
          const data = Buffer.concat(this._frag.chunks);
          const op = this._frag.opcode;
          this._frag = null;
          this._emitMessage({ kind: op === OP_TEXT ? 'text' : 'binary', data });
        }
      }
      return;
    }
    if (opcode === OP_TEXT || opcode === OP_BIN) {
      if (!fin) {
        this._frag = { opcode, chunks: [payload] };
        return;
      }
      this._emitMessage({ kind: opcode === OP_TEXT ? 'text' : 'binary', data: payload });
      return;
    }
    this._emitMessage({ kind: 'unknown', opcode, data: payload });
  }

  _emitMessage(m) {
    // hand to first matching waiter
    for (let i = 0; i < this.waiters.length; i++) {
      const w = this.waiters[i];
      let ok = false;
      try {
        ok = w.pred(m);
      } catch {
        ok = false;
      }
      if (ok) {
        this.waiters.splice(i, 1);
        w.resolve(m);
        return;
      }
    }
    this.inbox.push(m);
  }

  _finalizeClose(info) {
    if (this.closeInfo) return;
    this.closeInfo = info;
    this._emitMessage({ kind: 'close', code: info.code, reason: info.reason });
    this.emit('close', info);
  }

  _sendFrame(opcode, payload) {
    if (!this.socket || this.socket.destroyed) throw new Error('socket is closed');
    this.socket.write(encodeFrame(opcode, payload));
  }

  sendText(str) {
    this._sendFrame(OP_TEXT, Buffer.from(str, 'utf8'));
  }

  sendJson(obj) {
    this.sendText(JSON.stringify(obj));
  }

  sendBinary(buf) {
    this._sendFrame(OP_BIN, Buffer.isBuffer(buf) ? buf : Buffer.from(buf));
  }

  sendPing(payload = Buffer.alloc(0)) {
    this._sendFrame(OP_PING, payload);
  }

  sendClose(code = 1000, reason = '') {
    if (this._closeSent) return;
    this._closeSent = true;
    const r = Buffer.from(reason, 'utf8');
    const p = Buffer.alloc(2 + r.length);
    p.writeUInt16BE(code, 0);
    r.copy(p, 2);
    try {
      this._sendFrame(OP_CLOSE, p);
    } catch {}
  }

  /** Hard-close the TCP socket (simulates a crash / network drop, no WS close frame). */
  destroy() {
    try {
      this.socket.destroy();
    } catch {}
  }

  /**
   * Wait for the first received message matching `pred`.
   * Consumes it from the inbox. Rejects with a descriptive error on timeout.
   */
  waitFor(pred, { timeoutMs = 3000, label = 'message' } = {}) {
    if (typeof pred === 'string') {
      const type = pred;
      pred = (m) => m.kind === 'text' && jsonType(m) === type;
      label = label === 'message' ? type : label;
    }
    const idx = this.inbox.findIndex(pred);
    if (idx >= 0) {
      const [m] = this.inbox.splice(idx, 1);
      return Promise.resolve(m);
    }
    return new Promise((resolve, reject) => {
      const w = {
        pred,
        resolve: (m) => {
          clearTimeout(t);
          resolve(m);
        },
      };
      const t = setTimeout(() => {
        const i = this.waiters.indexOf(w);
        if (i >= 0) this.waiters.splice(i, 1);
        reject(
          new Error(
            `timeout after ${timeoutMs}ms waiting for ${label}; ` +
              `inbox=[${this.inbox.map(summarizeMessage).join(' | ')}]; ` +
              `close=${this.closeInfo ? JSON.stringify(this.closeInfo) : 'none'}`
          )
        );
      }, timeoutMs);
      this.waiters.push(w);
    });
  }

  /** Wait for a JSON text message of `type`; returns {msg, json}. */
  async waitJson(type, { timeoutMs = 3000, where = () => true, label } = {}) {
    const m = await this.waitFor(
      (x) => x.kind === 'text' && jsonType(x) === type && where(safeJson(x)),
      { timeoutMs, label: label || type }
    );
    return { msg: m, json: safeJson(m) };
  }

  waitClose(timeoutMs = 3000) {
    if (this.closeInfo) return Promise.resolve(this.closeInfo);
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => {
        this.off('close', onClose);
        reject(new Error(`timeout after ${timeoutMs}ms waiting for close; inbox=[${this.inbox.map(summarizeMessage).join(' | ')}]`));
      }, timeoutMs);
      const onClose = (info) => {
        clearTimeout(t);
        resolve(info);
      };
      this.once('close', onClose);
    });
  }

  /** Wait for the close message in the message stream (code from server). */
  async expectClose(timeoutMs = 3000) {
    const m = await this.waitFor((x) => x.kind === 'close', { timeoutMs, label: 'close frame' });
    return { code: m.code, reason: m.reason };
  }

  /** Remove and return all pending inbox messages. */
  drain() {
    return this.inbox.splice(0, this.inbox.length);
  }

  /** Wait until `ms` elapsed, collecting messages; returns what arrived. */
  async quiet(ms) {
    await new Promise((r) => setTimeout(r, ms));
    return this.drain();
  }
}

export function safeJson(m) {
  if (!m || m.kind !== 'text') return null;
  try {
    return JSON.parse(m.data.toString('utf8'));
  } catch {
    return null;
  }
}

export function jsonType(m) {
  const j = safeJson(m);
  return j && j.type;
}
