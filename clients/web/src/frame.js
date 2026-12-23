// JPEG stream frame decoding helpers (docs/PROTOCOL.md §7, v1.1).
// Pure module: operates on Uint8Array/Buffer views; no DOM.
//
// Frame layout (24-byte big-endian header + JPEG payload):
//   0..1   magic 'R' 'D' (0x52 0x44)
//   2      version = 1
//   3      flags: bit0 KEYFRAME, bits1..7 MUST be 0
//   4..7   seq (u32 BE, starts at 1, +1 per frame)
//   8..15  capture_ts_ms (u64 BE, host epoch ms)
//   16..17 width (u16 BE, 1..7680)
//   18..19 height (u16 BE, 1..7680)
//   20..23 jpeg_bytes (u32 BE; total = 24 + jpeg_bytes must be 25..524288)
// Payload MUST start FF D8 and end FF D9.

export const FRAME_HEADER_BYTES = 24;
export const FRAME_MAGIC_0 = 0x52; // 'R'
export const FRAME_MAGIC_1 = 0x44; // 'D'
export const FRAME_VERSION = 1;
export const MAX_FRAME_BYTES = 524288;
export const MAX_JPEG_BYTES = MAX_FRAME_BYTES - FRAME_HEADER_BYTES; // 524264
export const MIN_JPEG_BYTES = 4;
export const MAX_DIMENSION = 7680;

/**
 * Parse and validate a v1.1 frame header.
 * @param {Uint8Array|ArrayBuffer} input full WS binary message
 * @returns {{ok:true, header:{version:number,keyframe:boolean,flags:number,seq:number,captureTsMs:number,width:number,height:number,jpegBytes:number,totalBytes:number}, jpeg:Uint8Array}
 *          | {ok:false, error:string}}
 */
export function parseFrame(input) {
  const u8 = toU8(input);
  if (!u8) return { ok: false, error: 'not_bytes' };
  if (u8.byteLength < FRAME_HEADER_BYTES + MIN_JPEG_BYTES) return { ok: false, error: 'too_short' };
  if (u8.byteLength > MAX_FRAME_BYTES) return { ok: false, error: 'frame_too_large' };
  if (u8[0] !== FRAME_MAGIC_0 || u8[1] !== FRAME_MAGIC_1) return { ok: false, error: 'bad_magic' };
  if (u8[2] !== FRAME_VERSION) return { ok: false, error: 'bad_version' };
  const flags = u8[3];
  if ((flags & 0xfe) !== 0) return { ok: false, error: 'bad_flags' };
  const dv = new DataView(u8.buffer, u8.byteOffset, u8.byteLength);
  const seq = dv.getUint32(4, false);
  if (seq === 0) return { ok: false, error: 'bad_seq' };
  const captureTsMs = Number(dv.getBigUint64(8, false));
  const width = dv.getUint16(16, false);
  const height = dv.getUint16(18, false);
  const jpegBytes = dv.getUint32(20, false);
  if (width < 1 || width > MAX_DIMENSION || height < 1 || height > MAX_DIMENSION) return { ok: false, error: 'bad_dimensions' };
  if (jpegBytes < MIN_JPEG_BYTES || jpegBytes > MAX_JPEG_BYTES) return { ok: false, error: 'bad_jpeg_length' };
  if (u8.byteLength !== FRAME_HEADER_BYTES + jpegBytes) return { ok: false, error: 'length_mismatch' };
  const jpeg = u8.subarray(FRAME_HEADER_BYTES, FRAME_HEADER_BYTES + jpegBytes);
  if (jpeg[0] !== 0xff || jpeg[1] !== 0xd8) return { ok: false, error: 'bad_soi' };
  if (jpeg[jpegBytes - 2] !== 0xff || jpeg[jpegBytes - 1] !== 0xd9) return { ok: false, error: 'bad_eoi' };
  return {
    ok: true,
    header: {
      version: u8[2],
      flags,
      keyframe: (flags & 1) === 1,
      seq,
      captureTsMs,
      width,
      height,
      jpegBytes,
      totalBytes: u8.byteLength,
    },
    jpeg,
  };
}

/** Header-only view (no JPEG marker checks); returns null when invalid. */
export function parseFrameHeader(input) {
  const r = parseFrame(input);
  return r.ok ? r.header : null;
}

/**
 * Encode a v1.1 frame. Test/dev helper (the controller never sends frames).
 * @param {{seq:number,width:number,height:number,captureTsMs?:number,keyframe?:boolean,jpeg:Uint8Array}} f
 */
export function encodeFrame(f) {
  const jpeg = toU8(f.jpeg);
  if (!jpeg) throw new Error('jpeg must be bytes');
  const out = new Uint8Array(FRAME_HEADER_BYTES + jpeg.byteLength);
  const dv = new DataView(out.buffer);
  out[0] = FRAME_MAGIC_0;
  out[1] = FRAME_MAGIC_1;
  out[2] = FRAME_VERSION;
  out[3] = f.keyframe === false ? 0 : 1;
  dv.setUint32(4, f.seq >>> 0, false);
  dv.setBigUint64(8, BigInt(Math.round(f.captureTsMs ?? Date.now())), false);
  dv.setUint16(16, f.width, false);
  dv.setUint16(18, f.height, false);
  dv.setUint32(20, jpeg.byteLength, false);
  out.set(jpeg, FRAME_HEADER_BYTES);
  return out;
}

/**
 * Dropped-frame accounting from sequence numbers.
 * `lastSeq` = highest seq accepted so far (0 = none yet). A new session restarts
 * seq at 1, so the caller resets lastSeq when session.opened arrives.
 * Returns { dropped: number, lastSeq: number } where dropped counts gaps only
 * (duplicates / reordering are counted separately by the caller).
 */
export function accountSeq(lastSeq, seq) {
  if (!Number.isInteger(seq) || seq <= 0) return { dropped: 0, lastSeq };
  if (lastSeq === 0) return { dropped: Math.max(0, seq - 1), lastSeq: seq };
  if (seq > lastSeq) return { dropped: seq - lastSeq - 1, lastSeq: seq };
  return { dropped: 0, lastSeq };
}

/**
 * Letterbox ("contain") rect of a srcW×srcH frame inside a viewW×viewH stage.
 * All values are CSS pixels relative to the stage's top-left corner.
 */
export function computeContainRect(viewW, viewH, srcW, srcH) {
  const vw = Number(viewW);
  const vh = Number(viewH);
  const sw = Number(srcW);
  const sh = Number(srcH);
  if (!(vw > 0) || !(vh > 0) || !(sw > 0) || !(sh > 0)) return { x: 0, y: 0, w: 0, h: 0 };
  const scale = Math.min(vw / sw, vh / sh);
  const w = sw * scale;
  const h = sh * scale;
  return { x: (vw - w) / 2, y: (vh - h) / 2, w, h };
}

/**
 * Map a client point (e.g. PointerEvent.clientX/Y) onto the frame's normalised
 * 0..1 coordinates, using the content rect returned by computeContainRect
 * (converted to client coordinates by the caller).
 */
export function normalizePoint(clientX, clientY, contentRect) {
  const r = contentRect || { x: 0, y: 0, w: 0, h: 0 };
  if (!(r.w > 0) || !(r.h > 0)) return null;
  const x = (clientX - r.x) / r.w;
  const y = (clientY - r.y) / r.h;
  return { x: clamp01Round(x), y: clamp01Round(y) };
}

export function clamp01Round(v) {
  const n = Number(v);
  if (!Number.isFinite(n)) return 0;
  const c = Math.min(1, Math.max(0, n));
  return Math.round(c * 10000) / 10000;
}

/** Rolling frames-per-second meter. */
export function createFpsMeter(windowMs = 1000) {
  let samples = [];
  return {
    push(nowMs) {
      samples.push(nowMs);
      const cut = nowMs - windowMs;
      while (samples.length && samples[0] < cut) samples.shift();
    },
    value(nowMs) {
      const cut = nowMs - windowMs;
      while (samples.length && samples[0] < cut) samples.shift();
      if (samples.length < 2) return 0;
      const span = Math.max(1, nowMs - samples[0]);
      return Math.round(((samples.length - 1) * 1000 / span) * 10) / 10;
    },
    reset() {
      samples = [];
    },
  };
}

export function formatBytes(n) {
  const v = Number(n) || 0;
  if (v < 1024) return `${v} B`;
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(1)} KB`;
  return `${(v / (1024 * 1024)).toFixed(2)} MB`;
}

function toU8(input) {
  if (input instanceof Uint8Array) return input;
  if (input instanceof ArrayBuffer) return new Uint8Array(input);
  if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
  return null;
}
