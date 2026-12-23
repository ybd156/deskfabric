#!/usr/bin/env node
// Binary screen-frame test vectors for docs/PROTOCOL.md §7 / §13.
//
// Canonical truth is frames.json. This dependency-free Node script validates
// the vector set independently of any product codec.
//
// Usage:
//   node tests/e2e/vectors/frame_vectors.mjs --check
//   node tests/e2e/vectors/frame_vectors.mjs --emit DIR
//   node tests/e2e/vectors/frame_vectors.mjs --print-hex NAME
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const JSON_PATH = path.join(HERE, 'frames.json');
const doc = JSON.parse(fs.readFileSync(JSON_PATH, 'utf8'));
const C = doc.constants;

const HEADER_BYTES = C.header_bytes;
const MAX_FRAME_BYTES = C.max_frame_bytes;
const MAX_JPEG_BYTES = C.max_jpeg_bytes;
const MIN_JPEG_BYTES = C.min_jpeg_bytes;
const MIN_FRAME_BYTES = C.header_bytes + 1;
const MAX_DIM = C.max_dimension;
const MAGIC = '5244';
const VERSION = 0x01;
const RESERVED_FLAGS_MASK = 0xfe;

function materializePayload(v) {
  if (v.payload_hex !== undefined) return Buffer.from(v.payload_hex, 'hex');
  const r = v.payload_recipe;
  if (!r) return Buffer.alloc(0);
  const head = Buffer.from(r.head_hex || '', 'hex');
  const tail = Buffer.from(r.tail_hex || '', 'hex');
  const fill = r.fill_byte ? parseInt(r.fill_byte, 16) : 0;
  const mid = Math.max(0, r.size - head.length - tail.length);
  return Buffer.concat([head, Buffer.alloc(mid, fill), tail]);
}

function bytesOf(v) {
  return Buffer.concat([Buffer.from(v.header_hex || '', 'hex'), materializePayload(v)]);
}

function parseHeader(frame) {
  return {
    magic: frame.subarray(0, 2).toString('hex'),
    version: frame[2],
    flags: frame[3],
    seq: frame.readUInt32BE(4),
    capture_ts_ms: Number(frame.readBigUInt64BE(8)),
    width: frame.readUInt16BE(16),
    height: frame.readUInt16BE(18),
    jpeg_bytes: frame.readUInt32BE(20),
  };
}

function invalid(reason) {
  return { outcome: 'INVALID_FRAME', error_code: 'INVALID_FRAME', close_code: null, reason };
}

function classify(frame) {
  const n = frame.length;
  if (n > MAX_FRAME_BYTES) {
    return {
      outcome: 'FRAME_TOO_LARGE', error_code: 'FRAME_TOO_LARGE', close_code: 4009,
      reason: `length ${n} > ${MAX_FRAME_BYTES}`,
    };
  }
  if (n < MIN_FRAME_BYTES) return invalid(`length ${n} < ${MIN_FRAME_BYTES}`);
  const h = parseHeader(frame);
  if (h.magic !== MAGIC) return invalid(`magic ${h.magic} != ${MAGIC}`);
  if (h.version !== VERSION) return invalid(`version ${h.version} != 1`);
  if (h.flags & RESERVED_FLAGS_MASK) return invalid(`reserved flag bits set: flags=0x${h.flags.toString(16)}`);
  if (h.jpeg_bytes < MIN_JPEG_BYTES || h.jpeg_bytes > MAX_JPEG_BYTES) {
    return invalid(`jpeg_bytes ${h.jpeg_bytes} outside [${MIN_JPEG_BYTES}, ${MAX_JPEG_BYTES}]`);
  }
  if (n !== HEADER_BYTES + h.jpeg_bytes) {
    return invalid(`length ${n} != 24 + jpeg_bytes(${h.jpeg_bytes}) = ${HEADER_BYTES + h.jpeg_bytes}`);
  }
  if (h.width < 1 || h.width > MAX_DIM || h.height < 1 || h.height > MAX_DIM) {
    return invalid(`width/height ${h.width}x${h.height} outside [1, ${MAX_DIM}]`);
  }
  if (frame.subarray(HEADER_BYTES, HEADER_BYTES + 2).toString('hex') !== 'ffd8') {
    return invalid('payload does not start with FF D8');
  }
  if (frame.subarray(-2).toString('hex') !== 'ffd9') {
    return invalid('payload does not end with FF D9');
  }
  return { outcome: 'VALID', error_code: null, close_code: null, reason: 'ok' };
}

function hexOf(v) {
  return bytesOf(v).toString('hex');
}

let failures = 0;
function check(cond, message) {
  if (!cond) {
    failures++;
    console.error(`FAIL: ${message}`);
  }
}

function runCheck() {
  check(HEADER_BYTES === 24, 'header_bytes must be 24');
  check(MAX_FRAME_BYTES === 524288, 'max_frame_bytes must be 524288');
  check(MAX_JPEG_BYTES === 524264, 'max_jpeg_bytes must be 524264');
  check(MIN_JPEG_BYTES === 4, 'min_jpeg_bytes must be 4');
  check(doc.golden_hex.toLowerCase() === hexOf(doc.vectors.find((v) => v.name === 'golden_960x540')),
    'golden_hex does not match golden_960x540 vector');

  const golden = Buffer.from(doc.golden_hex, 'hex');
  let checked = 0;
  for (const v of doc.vectors) {
    const frame = bytesOf(v);
    check(frame.length === v.size_bytes, `${v.name}: size ${frame.length} != size_bytes ${v.size_bytes}`);
    const got = classify(frame);
    const exp = v.expected;
    check(got.outcome === exp.outcome, `${v.name}: outcome ${got.outcome} != ${exp.outcome} (${got.reason})`);
    check(got.error_code === (exp.error_code ?? null), `${v.name}: error_code ${got.error_code} != ${exp.error_code}`);
    check(got.close_code === (exp.close_code ?? null), `${v.name}: close_code ${got.close_code} != ${exp.close_code}`);

    const m = v.mutation_from_golden;
    if (m) {
      if (m.truncate_to !== undefined) {
        check(frame.equals(golden.subarray(0, m.truncate_to)), `${v.name}: not a truncation of golden at ${m.truncate_to}`);
        check(frame.length === m.truncate_to, `${v.name}: truncate_to mismatch`);
      } else {
        const off = m.offset;
        const goldenBytes = Buffer.from(m.golden_hex, 'hex');
        const valueBytes = Buffer.from(m.value_hex, 'hex');
        check(frame.subarray(off, off + valueBytes.length).equals(valueBytes), `${v.name}: mutation value mismatch`);
        check(golden.subarray(off, off + goldenBytes.length).equals(goldenBytes), `${v.name}: mutation golden_hex mismatch`);
        const reverted = Buffer.from(frame);
        goldenBytes.copy(reverted, off);
        check(reverted.equals(golden), `${v.name}: reverting mutation does not restore golden`);
      }
    }
    checked++;
  }
  if (failures) {
    console.error(`FAIL: ${failures} check(s) failed across ${checked} vectors`);
    process.exit(1);
  }
  console.log(`PASS: ${checked} vectors verified (proto 1 erratum v1.1)`);
}

const args = process.argv.slice(2);
if (args.includes('--check') || args.length === 0) {
  runCheck();
} else if (args[0] === '--emit') {
  const dir = args[1];
  if (!dir) throw new Error('--emit needs a directory');
  fs.mkdirSync(dir, { recursive: true });
  for (const v of doc.vectors) fs.writeFileSync(path.join(dir, `${v.name}.bin`), bytesOf(v));
  console.log(`emitted ${doc.vectors.length} vectors to ${dir}`);
} else if (args[0] === '--print-hex') {
  const name = args[1];
  const v = doc.vectors.find((x) => x.name === name);
  if (!v) throw new Error(`unknown vector: ${name}`);
  console.log(hexOf(v));
} else {
  console.error('usage: frame_vectors.mjs [--check | --emit DIR | --print-hex NAME]');
  process.exit(2);
}
