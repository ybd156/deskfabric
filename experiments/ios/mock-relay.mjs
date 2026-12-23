#!/usr/bin/env node
// Zero-dependency mock relay for the iOS/PWA controller spike.
//
//   GET  /                      -> static files from experiments/ios
//   WS   /ws?room=123456&role=host|controller
//        host  --binary--> relay --> every controller in the room (JPEG frames)
//        host  --text-----> relay --> every controller in the room (status JSON)
//        ctrl  --text-----> relay --> host (input JSON) + ack back to sender
//        any   {"type":"ping"} -> {"type":"pong"}
//
// Run:  node experiments/ios/mock-relay.mjs        (PORT=8787 HOST=0.0.0.0)

import http from 'node:http';
import fsp from 'node:fs/promises';
import path from 'node:path';
import crypto from 'node:crypto';
import { fileURLToPath } from 'node:url';

const ROOT = path.dirname(fileURLToPath(import.meta.url));
const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
const MAX_FRAME = 4 * 1024 * 1024;
const HEARTBEAT_MS = 15000;

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.webmanifest': 'application/manifest+json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.ico': 'image/x-icon',
  '.txt': 'text/plain; charset=utf-8',
  '.md': 'text/markdown; charset=utf-8',
};

function encodeFrame(opcode, payload = Buffer.alloc(0)) {
  const len = payload.length;
  let header;
  if (len < 126) {
    header = Buffer.alloc(2);
    header[1] = len;
  } else if (len < 65536) {
    header = Buffer.alloc(4);
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  header[0] = 0x80 | opcode;
  return Buffer.concat([header, payload]);
}

function wsUrl(port, room, role) {
  return `ws://127.0.0.1:${port}/ws?room=${room}&role=${role}`;
}

export function startMockRelay({ port = 8787, host = '127.0.0.1', quiet = false, serveStatic = true } = {}) {
  const log = (...args) => {
    if (!quiet) console.log('[mock-relay]', ...args);
  };

  /** @type {Map<string, {host: any, controllers: Set<any>, frames: number, inputs: number}>} */
  const rooms = new Map();
  const allConns = new Set();
  const sockets = new Set();
  let shuttingDown = false;

  function getRoom(id) {
    let r = rooms.get(id);
    if (!r) {
      r = { host: null, controllers: new Set(), frames: 0, inputs: 0 };
      rooms.set(id, r);
    }
    return r;
  }

  function send(conn, opcode, payload) {
    if (!conn || conn.closed || conn.socket.destroyed || conn.socket.writableEnded) return false;
    try {
      conn.socket.write(encodeFrame(opcode, payload));
      return true;
    } catch {
      cleanup(conn);
      return false;
    }
  }

  function sendJSON(conn, obj) {
    return send(conn, 0x1, Buffer.from(JSON.stringify(obj), 'utf8'));
  }

  function closeWith(conn, code, reason = '') {
    if (conn.closed) return;
    const r = Buffer.from(reason, 'utf8');
    const payload = Buffer.alloc(2 + r.length);
    payload.writeUInt16BE(code, 0);
    r.copy(payload, 2);
    try {
      conn.socket.write(encodeFrame(0x8, payload));
      conn.socket.end();
    } catch {
      /* ignore */
    }
    cleanup(conn);
  }

  function broadcast(room, opcode, payload, except = null) {
    for (const c of room.controllers) {
      if (c !== except) send(c, opcode, payload);
    }
  }

  function hostOnline(room) {
    return !!(room.host && !room.host.closed);
  }

  function cleanup(conn) {
    if (conn.cleaned) return;
    conn.cleaned = true;
    conn.closed = true;
    allConns.delete(conn);
    sockets.delete(conn.socket);
    const room = rooms.get(conn.room);
    if (!room) return;

    if (conn.role === 'host' && room.host === conn) {
      room.host = null;
      broadcast(room, 0x1, Buffer.from(JSON.stringify({ type: 'status', hostOnline: false, controllers: room.controllers.size })));
      log(`host left room ${conn.room}`);
    } else if (conn.role === 'controller') {
      room.controllers.delete(conn);
      if (room.host) sendJSON(room.host, { type: 'status', controllers: room.controllers.size });
      log(`controller left room ${conn.room} (${room.controllers.size} left)`);
    }
    if (!room.host && room.controllers.size === 0) rooms.delete(conn.room);
  }

  function dispatchMessage(conn, opcode, payload) {
    const room = rooms.get(conn.room);
    if (!room) return;

    if (opcode === 0x2) {
      if (conn.role !== 'host') {
        sendJSON(conn, { type: 'error', code: 'binary_not_allowed', message: 'only host may send binary frames' });
        return;
      }
      room.frames++;
      broadcast(room, 0x2, payload);
      return;
    }

    let msg;
    try {
      msg = JSON.parse(payload.toString('utf8'));
    } catch {
      sendJSON(conn, { type: 'error', code: 'bad_json' });
      return;
    }
    if (!msg || typeof msg !== 'object') {
      sendJSON(conn, { type: 'error', code: 'bad_json' });
      return;
    }

    if (msg.type === 'ping') {
      sendJSON(conn, { type: 'pong', ts: msg.ts ?? null, serverTs: Date.now() });
      return;
    }
    if (msg.type === 'hello') {
      sendJSON(conn, {
        type: 'welcome',
        role: conn.role,
        room: conn.room,
        hostOnline: hostOnline(room),
        controllers: room.controllers.size,
      });
      return;
    }

    if (conn.role === 'host') {
      broadcast(room, 0x1, payload, conn);
      return;
    }

    // Controller -> host
    room.inputs++;
    const forwarded = hostOnline(room);
    if (forwarded) send(room.host, 0x1, payload);
    sendJSON(conn, { type: 'ack', seq: msg.seq ?? null, forwarded, ts: Date.now() });
  }

  function handleFrame(conn, fin, opcode, payload) {
    if (conn.closed) return;
    switch (opcode) {
      case 0x8: // close
        try {
          conn.socket.write(encodeFrame(0x8, payload.subarray(0, 2)));
          conn.socket.end();
        } catch {
          /* ignore */
        }
        cleanup(conn);
        return;
      case 0x9: // ping
        send(conn, 0xa, payload);
        return;
      case 0xa: // pong
        conn.alive = true;
        return;
      case 0x1:
      case 0x2:
        if (conn.fragments) {
          closeWith(conn, 1002, 'unexpected data frame during fragmented message');
          return;
        }
        if (fin) {
          dispatchMessage(conn, opcode, payload);
        } else {
          conn.fragments = { opcode, parts: [payload], size: payload.length };
        }
        return;
      case 0x0: {
        if (!conn.fragments) {
          closeWith(conn, 1002, 'continuation without start');
          return;
        }
        conn.fragments.parts.push(payload);
        conn.fragments.size += payload.length;
        if (conn.fragments.size > MAX_FRAME) {
          closeWith(conn, 1009, 'message too large');
          return;
        }
        if (fin) {
          const { opcode: op, parts } = conn.fragments;
          conn.fragments = null;
          dispatchMessage(conn, op, Buffer.concat(parts));
        }
        return;
      }
      default:
        closeWith(conn, 1002, 'unsupported opcode');
    }
  }

  function onData(conn, chunk) {
    if (conn.closed) return;
    conn.buf = conn.buf && conn.buf.length ? Buffer.concat([conn.buf, chunk]) : chunk;
    while (!conn.closed) {
      const buf = conn.buf;
      if (buf.length < 2) return;
      const fin = (buf[0] & 0x80) !== 0;
      const opcode = buf[0] & 0x0f;
      const masked = (buf[1] & 0x80) !== 0;
      let len = buf[1] & 0x7f;
      let off = 2;
      if (len === 126) {
        if (buf.length < 4) return;
        len = buf.readUInt16BE(2);
        off = 4;
      } else if (len === 127) {
        if (buf.length < 10) return;
        const big = buf.readBigUInt64BE(2);
        if (big > BigInt(MAX_FRAME)) {
          closeWith(conn, 1009, 'frame too large');
          return;
        }
        len = Number(big);
        off = 10;
      }
      if (len > MAX_FRAME) {
        closeWith(conn, 1009, 'frame too large');
        return;
      }
      if (!masked) {
        closeWith(conn, 1002, 'client frames must be masked');
        return;
      }
      if (buf.length < off + 4 + len) return;
      const mask = buf.subarray(off, off + 4);
      const payload = Buffer.allocUnsafe(len);
      for (let i = 0; i < len; i++) payload[i] = buf[off + 4 + i] ^ mask[i & 3];
      conn.buf = buf.subarray(off + 4 + len);
      handleFrame(conn, fin, opcode, payload);
    }
  }

  function attach(role, roomId, socket, head) {
    const room = getRoom(roomId);
    const conn = {
      socket,
      role,
      room: roomId,
      buf: null,
      fragments: null,
      closed: false,
      cleaned: false,
      alive: true,
    };
    allConns.add(conn);
    sockets.add(socket);
    socket.setNoDelay?.(true);
    socket.on('data', (chunk) => onData(conn, chunk));
    socket.on('close', () => cleanup(conn));
    socket.on('error', () => {
      cleanup(conn);
      socket.destroy();
    });

    if (role === 'host') {
      if (room.host && !room.host.closed) {
        closeWith(room.host, 4000, 'replaced by a newer host');
      }
      room.host = conn;
      room.frames = 0;
    } else {
      room.controllers.add(conn);
    }

    sendJSON(conn, {
      type: 'welcome',
      role,
      room: roomId,
      hostOnline: hostOnline(room),
      controllers: room.controllers.size,
    });

    const status = Buffer.from(JSON.stringify({ type: 'status', hostOnline: hostOnline(room), controllers: room.controllers.size }));
    if (role === 'host') {
      sendJSON(conn, { type: 'status', hostOnline: true, controllers: room.controllers.size });
      broadcast(room, 0x1, status);
      log(`host joined room ${roomId}`);
    } else {
      broadcast(room, 0x1, status); // tell all controllers about the new controller count
      if (room.host) sendJSON(room.host, { type: 'status', controllers: room.controllers.size });
      log(`controller joined room ${roomId} (${room.controllers.size} online, host=${hostOnline(room)})`);
    }

    if (head && head.length) onData(conn, head);
  }

  async function serve(req, res) {
    if (!serveStatic) {
      res.writeHead(404).end('not found');
      return;
    }
    const url = new URL(req.url, 'http://localhost');
    if (url.pathname === '/healthz') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: true, rooms: rooms.size, connections: allConns.size }));
      return;
    }
    if (req.method !== 'GET' && req.method !== 'HEAD') {
      res.writeHead(405, { allow: 'GET, HEAD' }).end('method not allowed');
      return;
    }
    let pathname;
    try {
      pathname = decodeURIComponent(url.pathname);
    } catch {
      res.writeHead(400).end('bad path');
      return;
    }
    if (pathname === '/') pathname = '/index.html';
    const resolved = path.resolve(ROOT, '.' + pathname);
    if (resolved !== ROOT && !resolved.startsWith(ROOT + path.sep)) {
      res.writeHead(403).end('forbidden');
      return;
    }
    try {
      const stat = await fsp.stat(resolved);
      if (!stat.isFile()) throw new Error('not a file');
      const body = await fsp.readFile(resolved);
      res.writeHead(200, {
        'content-type': MIME[path.extname(resolved).toLowerCase()] || 'application/octet-stream',
        'content-length': body.length,
        'cache-control': 'no-store',
        'x-content-type-options': 'nosniff',
        // SECURITY §9.1: full policy as a header (frame-ancestors is ignored in <meta>).
        'content-security-policy':
          "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
        'referrer-policy': 'no-referrer',
      });
      res.end(req.method === 'HEAD' ? undefined : body);
    } catch {
      res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' }).end('404 not found');
    }
  }

  const server = http.createServer((req, res) => {
    serve(req, res).catch(() => {
      try {
        res.writeHead(500).end('internal error');
      } catch {
        /* ignore */
      }
    });
  });

  server.on('upgrade', (req, socket, head) => {
    socket.on('error', () => socket.destroy());
    const url = new URL(req.url, 'http://localhost');
    const role = url.searchParams.get('role') || '';
    const room = url.searchParams.get('room') || '';
    const key = req.headers['sec-websocket-key'];
    if (
      url.pathname !== '/ws' ||
      !key ||
      (role !== 'host' && role !== 'controller') ||
      !/^\d{4,8}$/.test(room) ||
      req.headers.upgrade?.toLowerCase() !== 'websocket'
    ) {
      socket.write('HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
      socket.destroy();
      return;
    }
    const accept = crypto.createHash('sha1').update(key + WS_GUID).digest('base64');
    socket.write(
      'HTTP/1.1 101 Switching Protocols\r\n' +
        'Upgrade: websocket\r\n' +
        'Connection: Upgrade\r\n' +
        `Sec-WebSocket-Accept: ${accept}\r\n\r\n`
    );
    attach(role, room, socket, head);
  });

  const heartbeat = setInterval(() => {
    for (const conn of allConns) {
      if (conn.closed) continue;
      if (!conn.alive) {
        closeWith(conn, 1001, 'heartbeat timeout');
        conn.socket.destroy();
        continue;
      }
      conn.alive = false;
      send(conn, 0x9, Buffer.from('hb'));
    }
  }, HEARTBEAT_MS);
  heartbeat.unref?.();

  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, host, () => {
      const actualPort = server.address().port;
      if (!quiet) {
        log(`listening http://127.0.0.1:${actualPort}/  ws://127.0.0.1:${actualPort}/ws?room=123456&role=controller`);
        log(`websocket url for this LAN host: ws://<your-lan-ip>:${actualPort}/ws`);
      }
      resolve({
        port: actualPort,
        host,
        url: `http://127.0.0.1:${actualPort}/`,
        wsUrl: (room, role) => wsUrl(actualPort, room, role),
        close: () =>
          new Promise((done) => {
            if (shuttingDown) return done();
            shuttingDown = true;
            clearInterval(heartbeat);
            for (const s of sockets) {
              try {
                s.destroy();
              } catch {
                /* ignore */
              }
            }
            sockets.clear();
            allConns.clear();
            rooms.clear();
            server.closeAllConnections?.();
            server.close(() => done());
          }),
      });
    });
  });
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const port = Number(process.env.PORT ?? 8787);
  const host = process.env.HOST ?? '0.0.0.0';
  const relay = await startMockRelay({ port, host });
  const stop = async () => {
    await relay.close();
    process.exit(0);
  };
  process.on('SIGINT', stop);
  process.on('SIGTERM', stop);
}
