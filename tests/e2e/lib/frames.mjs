// Screen-frame helpers shared by E2E cases. Vector truth lives in
// tests/e2e/vectors/frames.json; frame_vectors.mjs validates it.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
export const VECTORS_JSON = path.resolve(HERE, '..', 'vectors', 'frames.json');

export const MAX_FRAME_BYTES = 524288;
export const HEADER_BYTES = 24;

let _vectors = null;
function materializePayload(v) {
  if (v.payload_hex) return Buffer.from(v.payload_hex, 'hex');
  const r = v.payload_recipe;
  if (!r) return Buffer.alloc(0);
  const head = Buffer.from(r.head_hex || '', 'hex');
  const tail = Buffer.from(r.tail_hex || '', 'hex');
  const fill = r.fill_byte ? parseInt(r.fill_byte, 16) : 0;
  const mid = Math.max(0, r.size - head.length - tail.length);
  return Buffer.concat([head, Buffer.alloc(mid, fill), tail]);
}
export function vectors() {
  if (!_vectors) {
    const doc = JSON.parse(fs.readFileSync(VECTORS_JSON, 'utf8'));
    _vectors = doc.vectors.map((v) => ({
      ...v,
      bytes: Buffer.concat([Buffer.from(v.header_hex || '', 'hex'), materializePayload(v)]),
    }));
  }
  return _vectors;
}

export function vector(name) {
  const v = vectors().find((x) => x.name === name);
  if (!v) throw new Error(`unknown frame vector: ${name}`);
  return v;
}

/** Pseudo-JPEG payload of exactly n bytes: FF D8 + (n-4)*0x5A + FF D9. */
export function pseudoJpeg(n) {
  if (n < 4) throw new Error('pseudoJpeg needs n >= 4');
  const b = Buffer.alloc(n, 0x5a);
  b[0] = 0xff;
  b[1] = 0xd8;
  b[n - 2] = 0xff;
  b[n - 1] = 0xd9;
  return b;
}

/** Build a valid frame (header + jpeg). Defaults mirror the golden vector fields. */
export function buildFrame({
  seq = 1,
  ts = 1798000000000,
  width = 960,
  height = 540,
  jpeg = pseudoJpeg(12),
  flags = 1,
  version = 1,
  magic = 0x5244,
} = {}) {
  const h = Buffer.alloc(HEADER_BYTES);
  h.writeUInt16BE(magic, 0);
  h[2] = version;
  h[3] = flags;
  h.writeUInt32BE(seq >>> 0, 4);
  h.writeBigUInt64BE(BigInt(ts), 8);
  h.writeUInt16BE(width, 16);
  h.writeUInt16BE(height, 18);
  h.writeUInt32BE(jpeg.length, 20);
  return Buffer.concat([h, jpeg]);
}

export function frameWithJpegBytes(n, opts = {}) {
  return buildFrame({ ...opts, jpeg: pseudoJpeg(n) });
}

export function goldenFrame() {
  return Buffer.from(vector('golden_960x540').bytes);
}

/** Build a valid frame of exactly `total` bytes (total >= 28, <= 524288). */
export function frameOfTotalSize(total, opts = {}) {
  return frameWithJpegBytes(total - HEADER_BYTES, opts);
}
