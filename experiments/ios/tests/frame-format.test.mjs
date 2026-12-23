import test from 'node:test';
import assert from 'node:assert/strict';

import {
  FRAME_HEADER_BYTES,
  parseFrameHeader,
  extractJpeg,
  jpegFromBinary,
  MAX_FRAME_BYTES,
} from '../src/protocol-lite.js';

// Golden vector from docs/PROTOCOL.md §7 as amended by erratum v1.1
// (offset 20..23 is jpeg_bytes as u32 BE; the `reserved` field was removed).
// 36 bytes: header 24 + 12-byte JPEG payload.
const GOLDEN_HEX =
  '5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9';

function hex(s) {
  const out = new Uint8Array(s.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
  return out;
}

function mutate(bytes, index, value) {
  const copy = bytes.slice();
  copy[index] = value;
  return copy;
}

function setU32(bytes, offset, value) {
  const copy = bytes.slice();
  new DataView(copy.buffer).setUint32(offset, value, false);
  return copy;
}

test('golden vector parses exactly as documented (v1.1 u32 jpeg_bytes)', () => {
  const bytes = hex(GOLDEN_HEX);
  assert.equal(bytes.length, 36);
  const h = parseFrameHeader(bytes);
  assert.deepEqual(h.errors, []);
  assert.equal(h.ok, true);
  assert.deepEqual(h.magic, [0x52, 0x44]);
  assert.equal(h.version, 1);
  assert.equal(h.flags, 1);
  assert.equal(h.seq, 1);
  assert.equal(h.captureTsMs, 1798000000000);
  assert.equal(h.width, 960);
  assert.equal(h.height, 540);
  assert.equal(h.jpegBytes, 12);
  assert.equal(h.totalBytes, 36);
  // The header has no reserved field any more: offsets 20..23 are pure length.
  assert.equal('reserved' in h, false);

  const jpeg = extractJpeg(bytes);
  assert.ok(jpeg instanceof Uint8Array);
  assert.equal(FRAME_HEADER_BYTES, 24);
  assert.equal(jpeg.byteLength, 12);
  assert.equal(jpeg[0], 0xff);
  assert.equal(jpeg[1], 0xd8);
  assert.equal(jpeg[10], 0xff);
  assert.equal(jpeg[11], 0xd9);
  // A view, not a copy: it points into the original buffer.
  assert.equal(jpeg.buffer, bytes.buffer);
});

test('accepts ArrayBuffer and DataView inputs', () => {
  const bytes = hex(GOLDEN_HEX);
  assert.equal(parseFrameHeader(bytes.buffer).ok, true);
  assert.equal(parseFrameHeader(new DataView(bytes.buffer)).ok, true);
});

test('rejects bad magic / version / flags', () => {
  const bytes = hex(GOLDEN_HEX);
  assert.ok(parseFrameHeader(mutate(bytes, 0, 0x00)).errors.includes('bad_magic'));
  assert.ok(parseFrameHeader(mutate(bytes, 1, 0x00)).errors.includes('bad_magic'));
  assert.ok(parseFrameHeader(mutate(bytes, 2, 0x02)).errors.includes('bad_version'));
  assert.ok(parseFrameHeader(mutate(bytes, 3, 0x03)).errors.includes('reserved_flags_set'));
  assert.ok(parseFrameHeader(mutate(bytes, 3, 0x00)).ok, 'flags=0 has no reserved bits set');
});

test('jpeg_bytes=0 is rejected as jpeg_out_of_range (v1.1 negative vector)', () => {
  const zero = setU32(hex(GOLDEN_HEX), 20, 0);
  const h = parseFrameHeader(zero);
  assert.equal(h.ok, false);
  assert.equal(h.jpegBytes, 0);
  assert.ok(h.errors.includes('jpeg_out_of_range'));
  // A zero length cannot match the 36-byte buffer, so the length check also fires.
  assert.deepEqual(h.errors, ['jpeg_out_of_range', 'length_mismatch']);
});

test('jpeg_bytes not matching payload length is rejected (header 0000000D, payload 12 B)', () => {
  const bytes = hex(GOLDEN_HEX);
  const mismatch = setU32(bytes, 20, 13); // 0x0000000D
  assert.equal(mismatch[20], 0x00);
  assert.equal(mismatch[21], 0x00);
  assert.equal(mismatch[22], 0x00);
  assert.equal(mismatch[23], 0x0d);
  const h = parseFrameHeader(mismatch);
  assert.equal(h.ok, false);
  assert.equal(h.jpegBytes, 13);
  assert.deepEqual(h.errors, ['length_mismatch']);
});

test('a 100 KB frame (jpeg_bytes=102400, header bytes 20..23 = 00 01 90 00) is accepted', () => {
  const payloadLen = 102400;
  const frame = new Uint8Array(24 + payloadLen);
  frame.set(hex(GOLDEN_HEX).subarray(0, 24));
  new DataView(frame.buffer).setUint32(20, payloadLen, false);
  assert.deepEqual(Array.from(frame.subarray(20, 24)), [0x00, 0x01, 0x90, 0x00]);
  frame[24] = 0xff;
  frame[25] = 0xd8;
  frame[frame.length - 2] = 0xff;
  frame[frame.length - 1] = 0xd9;
  const h = parseFrameHeader(frame);
  assert.deepEqual(h.errors, []);
  assert.equal(h.ok, true);
  assert.equal(h.jpegBytes, payloadLen);
  assert.equal(h.totalBytes, 24 + payloadLen);
});

test('jpeg_bytes above the 524264 limit is rejected', () => {
  const bytes = hex(GOLDEN_HEX);
  assert.ok(parseFrameHeader(setU32(bytes, 20, 524265)).errors.includes('jpeg_out_of_range'));
  assert.ok(parseFrameHeader(setU32(bytes, 20, 0xffffffff)).errors.includes('jpeg_out_of_range'));
});

test('rejects truncated frames and non-JPEG payloads', () => {
  const bytes = hex(GOLDEN_HEX);

  // Truncated to header only / mid-header.
  assert.ok(parseFrameHeader(bytes.subarray(0, 24)).errors.includes('too_short'));
  assert.ok(parseFrameHeader(bytes.subarray(0, 10)).errors.includes('too_short'));
  assert.equal(parseFrameHeader(bytes.subarray(0, 10)).ok, false);

  // jpeg_bytes < 4 (e.g. 3 with a 3-byte payload → length matches, range does not).
  const tiny = new Uint8Array(27);
  tiny.set(hex(GOLDEN_HEX).subarray(0, 24));
  new DataView(tiny.buffer).setUint32(20, 3, false);
  const ht = parseFrameHeader(tiny);
  assert.equal(ht.ok, false);
  assert.ok(ht.errors.includes('jpeg_out_of_range'));
  assert.equal(ht.errors.includes('length_mismatch'), false);

  // Missing SOI / EOI.
  assert.ok(parseFrameHeader(mutate(bytes, 24, 0x00)).errors.includes('missing_soi'));
  assert.ok(parseFrameHeader(mutate(bytes, 35, 0x00)).errors.includes('missing_eoi'));

  // A raw JPEG without header is not a valid frame.
  assert.equal(parseFrameHeader(bytes.subarray(24)).ok, false);

  assert.equal(parseFrameHeader(null).errors[0], 'not_binary');
  assert.equal(extractJpeg(mutationBad()), null);
});

function mutationBad() {
  return mutate(hex(GOLDEN_HEX), 0, 0x00);
}

test('dimension bounds are 1..7680', () => {
  const bytes = hex(GOLDEN_HEX);
  // width = 0
  assert.ok(parseFrameHeader(mutate(mutate(bytes, 16, 0), 17, 0)).errors.includes('bad_width'));
  // width = 7681 = 0x1E01
  assert.ok(parseFrameHeader(mutate(mutate(bytes, 16, 0x1e), 17, 0x01)).errors.includes('bad_width'));
  // height = 7680 = 0x1E00 is allowed
  assert.ok(parseFrameHeader(mutate(mutate(bytes, 18, 0x1e), 19, 0x00)).ok);
  // height = 0
  assert.ok(parseFrameHeader(mutate(mutate(bytes, 18, 0), 19, 0)).errors.includes('bad_height'));
});

test('frames above 512 KiB are rejected as too_large', () => {
  const big = new Uint8Array(MAX_FRAME_BYTES + 1);
  big.set(hex(GOLDEN_HEX).subarray(0, 24));
  new DataView(big.buffer).setUint32(20, MAX_FRAME_BYTES + 1 - 24, false);
  big[24] = 0xff;
  big[25] = 0xd8;
  big[big.length - 2] = 0xff;
  big[big.length - 1] = 0xd9;
  const h = parseFrameHeader(big);
  assert.ok(h.errors.includes('too_large'));
  assert.ok(h.errors.includes('jpeg_out_of_range'));
  assert.equal(h.ok, false);
});

test('jpegFromBinary passes raw JPEG through and validates RD frames', () => {
  const frame = hex(GOLDEN_HEX);
  const fromFrame = jpegFromBinary(frame.buffer);
  assert.equal(fromFrame.byteLength, 12);
  assert.equal(fromFrame[0], 0xff);

  const raw = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 1, 2, 3, 0xff, 0xd9]);
  assert.equal(jpegFromBinary(raw), raw);

  // RD magic but corrupt header → null (never rendered as garbage).
  assert.equal(jpegFromBinary(mutate(frame, 2, 9)), null);
  // Random bytes → null.
  assert.equal(jpegFromBinary(new Uint8Array([1, 2, 3, 4])), null);
  assert.equal(jpegFromBinary(null), null);
});

test('seq wrap-around value 0 is representable', () => {
  const bytes = hex(GOLDEN_HEX);
  bytes.fill(0, 4, 8);
  const h = parseFrameHeader(bytes);
  assert.equal(h.ok, true);
  assert.equal(h.seq, 0);
});
