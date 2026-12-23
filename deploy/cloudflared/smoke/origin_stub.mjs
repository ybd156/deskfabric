#!/usr/bin/env node
// Minimal origin stub for the Cloudflare Tunnel smoke test (no dependencies).
//
// Mimics the two things the relay exposes through the tunnel:
//   * HTTP  GET /healthz  -> JSON with the headers the tunnel forwarded
//   * WS    GET /ws       -> echo server (text and binary frames, unchanged)
//
// Usage: node deploy/cloudflared/smoke/origin_stub.mjs [--bind 127.0.0.1] [--port 27183]
import net from 'node:net';
import crypto from 'node:crypto';

const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
const MAX_WS_MESSAGE = 8 * 1024 * 1024;
const INTERESTING = [
  'host', 'cf-connecting-ip', 'cf-ray', 'cf-visitor', 'cf-ipcountry',
  'x-forwarded-for', 'x-forwarded-proto', 'x-forwarded-host', 'origin',
  'user-agent', 'cdn-loop',
];

function parseArgs(argv) {
  const out = { bind: '127.0.0.1', port: 27183 };
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--bind') out.bind = argv[++i];
    else if (argv[i] === '--port') out.port = Number(argv[++i]);
  }
  return out;
}

function httpResponse(status, body, contentType = 'application/json') {
  const head = Buffer.from(
    `HTTP/1.1 ${status}\r\n` +
    `Content-Type: ${contentType}\r\n` +
    `Content-Length: ${body.length}\r\n` +
    'Cache-Control: no-store\r\n' +
    'Connection: close\r\n\r\n',
    'latin1',
  );
  return Buffer.concat([head, body]);
}

function parseRequest(raw) {
  const text = raw.toString('latin1');
  const lines = text.split('\r\n');
  const [method, path] = (lines[0] || '').split(' ');
  const headers = {};
  for (const line of lines.slice(1)) {
    const i = line.indexOf(':');
    if (i < 0) continue;
    const k = line.slice(0, i).trim().toLowerCase();
    if (!(k in headers)) headers[k] = line.slice(i + 1).trim();
  }
  return { method, path: path || '/', headers };
}

function sendWsFrame(sock, opcode, payload) {
  const n = payload.length;
  let head;
  if (n < 126) {
    head = Buffer.from([0x80 | opcode, n]);
  } else if (n < 65536) {
    head = Buffer.alloc(4);
    head[0] = 0x80 | opcode;
    head[1] = 126;
    head.writeUInt16BE(n, 2);
  } else {
    head = Buffer.alloc(10);
    head[0] = 0x80 | opcode;
    head[1] = 127;
    head.writeBigUInt64BE(BigInt(n), 2);
  }
  sock.write(Buffer.concat([head, payload]));
}

function handleSocket(sock) {
  let buf = Buffer.alloc(0);
  let upgraded = false;
  let wsBuf = Buffer.alloc(0);

  const processWs = () => {
    for (;;) {
      if (wsBuf.length < 2) return;
      const b1 = wsBuf[0];
      const b2 = wsBuf[1];
      const opcode = b1 & 0x0f;
      const masked = (b2 & 0x80) !== 0;
      let len = b2 & 0x7f;
      let pos = 2;
      if (len === 126) {
        if (wsBuf.length < 4) return;
        len = wsBuf.readUInt16BE(2);
        pos = 4;
      } else if (len === 127) {
        if (wsBuf.length < 10) return;
        len = Number(wsBuf.readBigUInt64BE(2));
        pos = 10;
      }
      if (len > MAX_WS_MESSAGE) {
        sock.destroy();
        return;
      }
      const maskLen = masked ? 4 : 0;
      if (wsBuf.length < pos + maskLen + len) return;
      const mask = masked ? wsBuf.subarray(pos, pos + 4) : null;
      const payload = Buffer.from(wsBuf.subarray(pos + maskLen, pos + maskLen + len));
      if (mask) {
        for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i % 4];
      }
      wsBuf = wsBuf.subarray(pos + maskLen + len);
      if (opcode === 0x8) {
        sendWsFrame(sock, 0x8, payload.subarray(0, 2));
        sock.end();
        return;
      }
      if (opcode === 0x9) {
        sendWsFrame(sock, 0xa, payload);
        continue;
      }
      if (opcode === 0xa) continue;
      if (opcode === 0x1 || opcode === 0x2) {
        sendWsFrame(sock, opcode, payload);
        continue;
      }
    }
  };

  sock.on('data', (chunk) => {
    if (upgraded) {
      wsBuf = Buffer.concat([wsBuf, chunk]);
      processWs();
      return;
    }
    buf = Buffer.concat([buf, chunk]);
    const idx = buf.indexOf('\r\n\r\n');
    if (idx < 0) return;
    const raw = buf.subarray(0, idx);
    const rest = buf.subarray(idx + 4);
    buf = Buffer.alloc(0);
    const { method, path, headers } = parseRequest(raw);
    const pathname = path.split('?')[0];

    if (headers.upgrade?.toLowerCase() === 'websocket' && pathname === '/ws') {
      const key = headers['sec-websocket-key'];
      if (!key) {
        sock.end(httpResponse('400 Bad Request', Buffer.from('{"error":"missing key"}', 'utf8')));
        return;
      }
      const accept = crypto.createHash('sha1').update(key + WS_GUID).digest('base64');
      sock.write(
        'HTTP/1.1 101 Switching Protocols\r\n' +
        'Upgrade: websocket\r\n' +
        'Connection: Upgrade\r\n' +
        `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
      );
      upgraded = true;
      wsBuf = rest;
      process.stdout.write(
        `[ws] open path=${path} origin=${headers.origin} cf-connecting-ip=${headers['cf-connecting-ip']}\n`,
      );
      processWs();
      return;
    }

    if (method === 'GET' && pathname === '/healthz') {
      const forwarded = {};
      for (const k of INTERESTING) if (k in headers) forwarded[k] = headers[k];
      const body = Buffer.from(JSON.stringify({
        ok: true,
        service: 'origin-stub',
        path,
        ts: Math.floor(Date.now() / 1000),
        headers: forwarded,
      }), 'utf8');
      sock.end(httpResponse('200 OK', body));
      return;
    }
    if (method === 'GET' && pathname === '/') {
      sock.end(httpResponse('200 OK', Buffer.from('origin-stub: PWA placeholder', 'utf8'), 'text/plain; charset=utf-8'));
      return;
    }
    sock.end(httpResponse('404 Not Found', Buffer.from('{"error":"not found"}', 'utf8')));
  });

  sock.on('error', () => {});
}

const args = parseArgs(process.argv.slice(2));
const server = net.createServer(handleSocket);
server.listen(args.port, args.bind, () => {
  process.stdout.write(`origin-stub listening on http://${args.bind}:${args.port}\n`);
});
process.on('SIGINT', () => server.close(() => process.exit(0)));
