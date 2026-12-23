#!/usr/bin/env node
// WebSocket echo probe for the Cloudflare Tunnel smoke test.
// Uses Node >= 22 built-in WebSocket (no npm dependencies).
//
//   node ws_echo_client.mjs wss://<tunnel-host>/ws [--binary-kib 512] [--timeout-ms 15000]
//
// Exit code 0 only if: text echo matches, binary echo matches byte-for-byte,
// and both round-trips finish inside the timeout.

const args = process.argv.slice(2);
const url = args.find((a) => !a.startsWith('--'));
if (!url) {
  console.error('usage: node ws_echo_client.mjs <ws-url> [--binary-kib N] [--timeout-ms N]');
  process.exit(2);
}
const opt = (name, dflt) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 && args[i + 1] ? Number(args[i + 1]) : dflt;
};
const binaryKib = opt('binary-kib', 512);
const timeoutMs = opt('timeout-ms', 15000);

const textPayload = `ping-${Date.now()}`;
const binarySize = binaryKib * 1024;
const binaryPayload = new Uint8Array(binarySize);
for (let i = 0; i < binarySize; i++) binaryPayload[i] = i % 251;

const out = {
  url,
  binary_kib: binaryKib,
  text_ok: false,
  binary_ok: false,
  text_rtt_ms: null,
  binary_rtt_ms: null,
  error: null,
};

const ws = new WebSocket(url);
ws.binaryType = 'arraybuffer';

const timer = setTimeout(() => {
  out.error = `timeout after ${timeoutMs} ms`;
  finish(1);
}, timeoutMs);

let stage = 'open';
let t0 = 0;

function finish(code) {
  clearTimeout(timer);
  try {
    ws.close();
  } catch {}
  console.log(JSON.stringify(out));
  setTimeout(() => process.exit(code), 50);
}

ws.onopen = () => {
  stage = 'text';
  t0 = performance.now();
  ws.send(textPayload);
};

ws.onmessage = (ev) => {
  if (stage === 'text') {
    out.text_ok = typeof ev.data === 'string' && ev.data === textPayload;
    out.text_rtt_ms = Math.round((performance.now() - t0) * 10) / 10;
    stage = 'binary';
    t0 = performance.now();
    ws.send(binaryPayload);
  } else if (stage === 'binary') {
    out.binary_rtt_ms = Math.round((performance.now() - t0) * 10) / 10;
    let ok = false;
    if (ev.data instanceof ArrayBuffer) {
      const got = new Uint8Array(ev.data);
      ok = got.length === binarySize;
      if (ok) {
        for (let i = 0; i < binarySize; i++) {
          if (got[i] !== binaryPayload[i]) {
            ok = false;
            break;
          }
        }
      }
    }
    out.binary_ok = ok;
    finish(out.text_ok && out.binary_ok ? 0 : 1);
  }
};

ws.onerror = (ev) => {
  out.error = `websocket error: ${ev?.message || ev?.error?.message || 'unknown'}`;
  finish(1);
};

ws.onclose = (ev) => {
  if (stage !== 'done' && !out.text_ok) {
    out.error = out.error || `closed code=${ev.code} reason=${ev.reason || '-'}`;
    finish(1);
  }
};
