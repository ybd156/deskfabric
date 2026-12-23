// Generates the PWA icons (PNG, no dependencies).
// Usage: node scripts/make-icons.mjs   (from clients/web)
// Outputs: icons/icon-180.png, icon-192.png, icon-512.png.

import { deflateSync } from 'node:zlib';
import { writeFileSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const outDir = path.resolve(here, '..', 'icons');

// ---- tiny PNG encoder (RGBA8, filter 0) -----------------------------------
const CRC_TABLE = new Uint32Array(256);
for (let n = 0; n < 256; n++) {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  CRC_TABLE[n] = c >>> 0;
}
function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const t = Buffer.from(type, 'latin1');
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([t, data])), 0);
  return Buffer.concat([len, t, data, crc]);
}
function encodePng(width, height, rgba) {
  const sig = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;
  const raw = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) {
    raw[y * (width * 4 + 1)] = 0;
    rgba.copy(raw, y * (width * 4 + 1) + 1, y * width * 4, (y + 1) * width * 4);
  }
  const idat = deflateSync(raw, { level: 9 });
  return Buffer.concat([sig, chunk('IHDR', ihdr), chunk('IDAT', idat), chunk('IEND', Buffer.alloc(0))]);
}

// ---- drawing helpers (all coordinates in 512-space) -----------------------
const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
const mix = (a, b, t) => a + (b - a) * t;

function sdRoundRect(px, py, cx, cy, hw, hh, r) {
  const qx = Math.abs(px - cx) - (hw - r);
  const qy = Math.abs(py - cy) - (hh - r);
  const ax = Math.max(qx, 0);
  const ay = Math.max(qy, 0);
  return Math.hypot(ax, ay) + Math.min(Math.max(qx, qy), 0) - r;
}

function hex(c) {
  return [(c >> 16) & 255, (c >> 8) & 255, c & 255];
}

function render(size) {
  const S = 512;
  const rgba = Buffer.alloc(size * size * 4);
  const top = hex(0x12233d);
  const bot = hex(0x060c16);
  const ink = hex(0xe8f4ff);
  const accent = hex(0x4fd1c5);
  const dimInk = hex(0x8fb3d9);

  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const ux = ((x + 0.5) / size) * S;
      const uy = ((y + 0.5) / size) * S;
      const aa = Math.max(1.0, (S / size) * 1.15); // edge softness in 512-space

      // background: vertical gradient + soft radial glow behind the monitor
      const g = uy / S;
      let r = mix(top[0], bot[0], g);
      let gr = mix(top[1], bot[1], g);
      let b = mix(top[2], bot[2], g);
      const glow = Math.exp(-(((ux - 256) ** 2 + (uy - 236) ** 2) / (2 * 150 * 150)));
      r += 14 * glow;
      gr += 34 * glow;
      b += 44 * glow;

      const cov = (d) => clamp(0.5 - d / aa, 0, 1); // coverage of SDF d

      // monitor outline
      const dMonitor = Math.abs(sdRoundRect(ux, uy, 256, 246, 148, 102, 26)) - 11;
      // stand neck + base
      const dNeck = sdRoundRect(ux, uy, 256, 366, 16, 22, 4) - 0;
      const dBase = sdRoundRect(ux, uy, 256, 396, 70, 9, 9);
      // accent dot + inner bars (a tiny "desktop" hint inside the screen)
      const dDot = Math.hypot(ux - 256, uy - 246) - 24;
      const dBracket = Math.abs(sdRoundRect(ux, uy, 256, 246, 70, 44, 12)) - 6;

      let c = 0;
      // bracket (dim)
      c = cov(dBracket);
      r = mix(r, dimInk[0], c);
      gr = mix(gr, dimInk[1], c);
      b = mix(b, dimInk[2], c);
      // monitor outline
      c = cov(dMonitor);
      r = mix(r, ink[0], c);
      gr = mix(gr, ink[1], c);
      b = mix(b, ink[2], c);
      // neck + base
      c = Math.max(cov(dNeck), cov(dBase));
      r = mix(r, ink[0], c);
      gr = mix(gr, ink[1], c);
      b = mix(b, ink[2], c);
      // accent dot
      c = cov(dDot);
      r = mix(r, accent[0], c);
      gr = mix(gr, accent[1], c);
      b = mix(b, accent[2], c);

      const o = (y * size + x) * 4;
      rgba[o] = Math.round(clamp(r, 0, 255));
      rgba[o + 1] = Math.round(clamp(gr, 0, 255));
      rgba[o + 2] = Math.round(clamp(b, 0, 255));
      rgba[o + 3] = 255;
    }
  }
  return encodePng(size, size, rgba);
}

mkdirSync(outDir, { recursive: true });
for (const size of [180, 192, 512]) {
  const png = render(size);
  const file = path.join(outDir, `icon-${size}.png`);
  writeFileSync(file, png);
  console.log(`wrote ${file} (${png.length} bytes, ${size}x${size})`);
}
