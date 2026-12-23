// PROVISIONAL spike protocol ("spike-0"). It only exists so the experiment can
// run end-to-end against mock-relay.mjs and the in-page mock host. The frozen
// protocol from docs/PROTOCOL.md supersedes this module in clients/web/.

export const PROTOCOL_VERSION = 'spike-0';
export const ROOM_RE = /^\d{6}$/;
export const ROLES = ['host', 'controller'];

export function buildWsUrl({ origin, room, role, token = '' }) {
  const u = new URL('/ws', origin);
  u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
  u.searchParams.set('room', room);
  u.searchParams.set('role', role);
  if (token) u.searchParams.set('token', token);
  return u.toString();
}

export function safeParse(text) {
  try {
    const v = JSON.parse(text);
    return v && typeof v === 'object' ? v : null;
  } catch {
    return null;
  }
}

export const msg = {
  hello(device = {}) {
    return { type: 'hello', v: PROTOCOL_VERSION, device };
  },
  hostHello(info = {}) {
    return { type: 'host_hello', v: PROTOCOL_VERSION, ...info };
  },
  input(seq, action) {
    return { type: 'input', seq, action };
  },
  pointer(action, fields) {
    return { type: 'input', seq: 0, action: { type: 'pointer', action, ...fields } };
  },
  key(key, action, { code = '', repeat = false, modifiers = {} } = {}) {
    return { type: 'input', seq: 0, action: { type: 'key', key, code, action, repeat, modifiers } };
  },
  text(text) {
    return { type: 'input', seq: 0, action: { type: 'text', text } };
  },
  wheel(dx, dy) {
    return { type: 'input', seq: 0, action: { type: 'wheel', dx, dy } };
  },
  ping(ts = Date.now()) {
    return { type: 'ping', ts };
  },
};

/** Classifies a server->controller JSON message for the app's dispatcher. */
export function classifyServerMessage(m) {
  if (!m || typeof m !== 'object' || typeof m.type !== 'string') return 'unknown';
  switch (m.type) {
    case 'welcome':
    case 'status':
    case 'ack':
    case 'pong':
    case 'error':
    case 'host_hello':
    case 'host_stats':
    case 'frame_info':
    case 'clipboard':
    case 'pong_host':
      return m.type;
    default:
      return 'unknown';
  }
}

// ---------------------------------------------------------------------------
// Frozen v1 binary frame header (docs/PROTOCOL.md §7). Used by the spike to
// verify that a browser-side parser can run the same validation as the relay.
// The spike's mock relay sends raw JPEG (spike-0); the t7 PWA feeds every
// binary frame through parseFrameHeader/extractJpeg before rendering.
// ---------------------------------------------------------------------------

export const FRAME_HEADER_BYTES = 24;
export const FRAME_MAGIC_0 = 0x52; // 'R'
export const FRAME_MAGIC_1 = 0x44; // 'D'
export const FRAME_VERSION = 1;
export const FRAME_FLAG_KEYFRAME = 0x01;
export const MAX_FRAME_BYTES = 524288;
export const MAX_FRAME_DIMENSION = 7680;

/**
 * Validates and decodes the 24-byte big-endian screen-frame header.
 * Accepts Uint8Array / ArrayBuffer / DataView. Never throws.
 *
 * v1.1 erratum (PROTOCOL.md §7): offset 20..23 is `jpeg_bytes` as u32 BE and
 * there is no `reserved` field (the original u16 could not encode the legal
 * range 1..524264).
 *
 * Returns { ok, errors[], magic, version, flags, seq, captureTsMs, width,
 *           height, jpegBytes, totalBytes }.
 */
export function parseFrameHeader(input) {
  const u8 = toU8(input);
  const errors = [];
  const out = {
    ok: false,
    errors,
    magic: null,
    version: null,
    flags: null,
    seq: null,
    captureTsMs: null,
    width: null,
    height: null,
    jpegBytes: null,
    totalBytes: u8 ? u8.byteLength : 0,
  };
  if (!u8) {
    errors.push('not_binary');
    return out;
  }
  const len = u8.byteLength;
  if (len < FRAME_HEADER_BYTES + 1) errors.push('too_short');
  if (len > MAX_FRAME_BYTES) errors.push('too_large');
  if (len < FRAME_HEADER_BYTES) return out;

  const dv = new DataView(u8.buffer, u8.byteOffset, len);
  out.magic = [u8[0], u8[1]];
  out.version = u8[2];
  out.flags = u8[3];
  out.seq = dv.getUint32(4, false);
  const ts = dv.getBigUint64(8, false);
  out.captureTsMs = ts <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(ts) : null;
  out.width = dv.getUint16(16, false);
  out.height = dv.getUint16(18, false);
  out.jpegBytes = dv.getUint32(20, false);

  if (out.magic[0] !== FRAME_MAGIC_0 || out.magic[1] !== FRAME_MAGIC_1) errors.push('bad_magic');
  if (out.version !== FRAME_VERSION) errors.push('bad_version');
  if ((out.flags & ~FRAME_FLAG_KEYFRAME) !== 0) errors.push('reserved_flags_set');
  if (out.width < 1 || out.width > MAX_FRAME_DIMENSION) errors.push('bad_width');
  if (out.height < 1 || out.height > MAX_FRAME_DIMENSION) errors.push('bad_height');
  if (out.jpegBytes < 4 || out.jpegBytes > MAX_FRAME_BYTES - FRAME_HEADER_BYTES) errors.push('jpeg_out_of_range');
  if (len >= FRAME_HEADER_BYTES + 1 && len !== FRAME_HEADER_BYTES + out.jpegBytes) errors.push('length_mismatch');

  if (len >= FRAME_HEADER_BYTES + 2 && !(u8[24] === 0xff && u8[25] === 0xd8)) errors.push('missing_soi');
  if (len >= FRAME_HEADER_BYTES + 2 && !(u8[len - 2] === 0xff && u8[len - 1] === 0xd9)) errors.push('missing_eoi');

  out.ok = errors.length === 0;
  return out;
}

/** Returns the JPEG payload (view, not copy) for a valid frame, else null. */
export function extractJpeg(input) {
  const u8 = toU8(input);
  if (!u8) return null;
  const header = parseFrameHeader(u8);
  if (!header.ok) return null;
  return u8.subarray(FRAME_HEADER_BYTES);
}

/**
 * Convenience for rendering paths: a valid v1 frame yields its JPEG payload;
 * anything else (e.g. raw JPEG from the spike-0 mock relay) is passed through
 * unchanged. Returns null for invalid binary input.
 */
export function jpegFromBinary(input) {
  const u8 = toU8(input);
  if (!u8) return null;
  if (u8.byteLength >= 2 && u8[0] === FRAME_MAGIC_0 && u8[1] === FRAME_MAGIC_1) {
    return extractJpeg(u8);
  }
  if (u8.byteLength >= 2 && u8[0] === 0xff && u8[1] === 0xd8) return u8;
  return null;
}

function toU8(input) {
  if (!input) return null;
  if (input instanceof Uint8Array) return input;
  if (input instanceof ArrayBuffer) return new Uint8Array(input);
  if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
  return null;
}
