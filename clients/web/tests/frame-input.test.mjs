// Unit tests for clients/web/src/frame.js + src/input.js (protocol v1.1 §6/§7).
import test from 'node:test';
import assert from 'node:assert/strict';
import * as F from '../src/frame.js';
import * as I from '../src/input.js';
import { KEY_CODES } from '../src/protocol.js';

const GOLDEN_HEADER_HEX = '5244010100000001000001a2a12b8c0003c0021c0000000c';
const GOLDEN_JPEG_HEX = 'ffd8ffe000104a464946ffd9';
const GOLDEN_TS = Number(0x1a2a12b8c00n); // capture_ts_ms as big-endian u64

function frameBytes({ seq = 1, ts = GOLDEN_TS, width = 960, height = 540, keyframe = true, jpeg = Buffer.from(GOLDEN_JPEG_HEX, 'hex') } = {}) {
  return F.encodeFrame({ seq, ts, captureTsMs: ts, width, height, keyframe, jpeg: new Uint8Array(jpeg) });
}
const hex = (u8) => Buffer.from(u8).toString('hex');

test('frame: golden v1.1 header + payload round-trip', () => {
  const bytes = frameBytes();
  assert.equal(hex(bytes), GOLDEN_HEADER_HEX + GOLDEN_JPEG_HEX);
  const r = F.parseFrame(bytes);
  assert.equal(r.ok, true);
  assert.deepEqual(r.header, {
    version: 1, flags: 1, keyframe: true, seq: 1, captureTsMs: GOLDEN_TS,
    width: 960, height: 540, jpegBytes: 12, totalBytes: 36,
  });
  assert.equal(hex(r.jpeg), GOLDEN_JPEG_HEX);
  // accepts ArrayBuffer and a non-zero-offset view (e.g. Buffer.from(arrayBuffer))
  assert.equal(F.parseFrame(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)).ok, true);
  const shifted = new Uint8Array(bytes.byteLength + 8);
  shifted.set(bytes, 4);
  assert.equal(F.parseFrame(shifted.subarray(4, 4 + bytes.byteLength)).ok, true);
});

test('frame: keyframe flag 0 accepted, reserved flag bits rejected', () => {
  const kf = F.parseFrame(frameBytes({ keyframe: false }));
  assert.equal(kf.ok, true);
  assert.equal(kf.header.keyframe, false);
  for (const bad of [0x02, 0x04, 0x80, 0xff]) {
    const b = frameBytes();
    b[3] = bad;
    assert.equal(F.parseFrame(b).error, 'bad_flags', `flags 0x${bad.toString(16)}`);
  }
});

test('frame: every malformed case is rejected with a named error', () => {
  const base = frameBytes();
  const mut = (fn) => { const b = new Uint8Array(base); fn(b); return b; };
  assert.equal(F.parseFrame(new Uint8Array(0)).error, 'too_short');
  assert.equal(F.parseFrame(base.subarray(0, 27)).error, 'too_short');
  assert.equal(F.parseFrame(new Uint8Array(524289)).error, 'frame_too_large');
  assert.equal(F.parseFrame(mut((b) => { b[0] = 0x00; })).error, 'bad_magic');
  assert.equal(F.parseFrame(mut((b) => { b[2] = 2; })).error, 'bad_version');
  assert.equal(F.parseFrame(mut((b) => { b[4] = b[5] = b[6] = b[7] = 0; })).error, 'bad_seq');
  // width / height bounds
  assert.equal(F.parseFrame(frameBytes({ width: 0 })).error, 'bad_dimensions');
  assert.equal(F.parseFrame(frameBytes({ height: 0 })).error, 'bad_dimensions');
  assert.equal(F.parseFrame(frameBytes({ width: 7681 })).error, 'bad_dimensions');
  assert.equal(F.parseFrame(frameBytes({ width: 7680, height: 7680 })).ok, true);
  // jpeg length vs actual size
  assert.equal(F.parseFrame(mut((b) => { b[23] = b[23] + 1; })).error, 'length_mismatch');
  assert.equal(F.parseFrame(mut((b) => { b[20] = b[21] = b[22] = 0; b[23] = 3; })).error, 'bad_jpeg_length');
  // JPEG markers
  assert.equal(F.parseFrame(mut((b) => { b[24] = 0x00; })).error, 'bad_soi');
  assert.equal(F.parseFrame(mut((b) => { b[b.length - 1] = 0x00; })).error, 'bad_eoi');
  assert.equal(F.parseFrame(null).error, 'not_bytes');
  assert.equal(F.parseFrame('nope').error, 'not_bytes');
  // max-size valid frame: 524288 total → 524264 jpeg bytes
  const big = new Uint8Array(524288);
  big[0] = 0x52; big[1] = 0x44; big[2] = 1; big[3] = 1;
  new DataView(big.buffer).setUint32(4, 7, false);
  new DataView(big.buffer).setBigUint64(8, 1n, false);
  new DataView(big.buffer).setUint16(16, 1920, false);
  new DataView(big.buffer).setUint16(18, 1080, false);
  new DataView(big.buffer).setUint32(20, 524264, false);
  big[24] = 0xff; big[25] = 0xd8; big[524286] = 0xff; big[524287] = 0xd9;
  const bigR = F.parseFrame(big);
  assert.equal(bigR.ok, true);
  assert.equal(bigR.header.jpegBytes, 524264);
  // one byte too large
  assert.equal(F.parseFrame(new Uint8Array(big.byteLength + 1)).error, 'frame_too_large');
});

test('frame: accountSeq counts gaps, ignores duplicates / reorder, resets on 0', () => {
  assert.deepEqual(F.accountSeq(0, 1), { dropped: 0, lastSeq: 1 });
  assert.deepEqual(F.accountSeq(0, 3), { dropped: 2, lastSeq: 3 });
  assert.deepEqual(F.accountSeq(3, 4), { dropped: 0, lastSeq: 4 });
  assert.deepEqual(F.accountSeq(3, 6), { dropped: 2, lastSeq: 6 });
  assert.deepEqual(F.accountSeq(6, 5), { dropped: 0, lastSeq: 6 });
  assert.deepEqual(F.accountSeq(6, 6), { dropped: 0, lastSeq: 6 });
  assert.deepEqual(F.accountSeq(6, 0), { dropped: 0, lastSeq: 6 });
});

test('frame: computeContainRect letterboxes and normalizePoint maps to 0..1', () => {
  // 16:9 source inside a portrait-ish stage → horizontal letterbox
  const r = F.computeContainRect(400, 800, 1600, 900);
  assert.deepEqual(r, { x: 0, y: 287.5, w: 400, h: 225 });
  // tall source inside a wide stage → pillarbox
  const r2 = F.computeContainRect(1000, 500, 500, 1000);
  assert.deepEqual(r2, { x: 375, y: 0, w: 250, h: 500 });
  assert.deepEqual(F.computeContainRect(0, 500, 100, 100), { x: 0, y: 0, w: 0, h: 0 });
  assert.deepEqual(F.computeContainRect(500, 500, 0, 100), { x: 0, y: 0, w: 0, h: 0 });

  const rect = { x: 100, y: 50, w: 200, h: 100 };
  assert.deepEqual(F.normalizePoint(100, 50, rect), { x: 0, y: 0 });
  assert.deepEqual(F.normalizePoint(300, 150, rect), { x: 1, y: 1 });
  assert.deepEqual(F.normalizePoint(200, 100, rect), { x: 0.5, y: 0.5 });
  // outside the content rect clamps to the edges (touch on letterbox maps to border)
  assert.deepEqual(F.normalizePoint(0, 0, rect), { x: 0, y: 0 });
  assert.deepEqual(F.normalizePoint(999, 999, rect), { x: 1, y: 1 });
  assert.equal(F.normalizePoint(10, 10, { x: 0, y: 0, w: 0, h: 0 }), null);
  assert.equal(F.clamp01Round(0.123456), 0.1235);
  assert.equal(F.clamp01Round(NaN), 0);
  assert.equal(F.clamp01Round(-3), 0);
  assert.equal(F.clamp01Round(3), 1);
});

test('frame: fps meter, formatBytes', () => {
  const m = F.createFpsMeter(1000);
  m.push(1000); m.push(1100); m.push(1200);
  assert.equal(m.value(1200), 10); // 2 intervals over 200ms
  assert.equal(m.value(5000), 0); // window expired
  m.reset();
  assert.equal(m.value(6000), 0);
  assert.equal(F.formatBytes(0), '0 B');
  assert.equal(F.formatBytes(1023), '1023 B');
  assert.equal(F.formatBytes(1024), '1.0 KB');
  assert.equal(F.formatBytes(524288), '512.0 KB');
  assert.equal(F.formatBytes(2 * 1024 * 1024), '2.00 MB');
});

test('input: pointer builders clamp, snap buttons, reject empty scroll', () => {
  assert.deepEqual(I.makeMove(-0.2, 1.5), { kind: 'pointer.move', x: 0, y: 1 });
  assert.deepEqual(I.makeClick(0.25, 0.75), { kind: 'pointer.click', x: 0.25, y: 0.75, button: 'left', count: 1 });
  assert.deepEqual(I.makeClick(0.5, 0.5, { button: 'middle', count: 2 }), { kind: 'pointer.click', x: 0.5, y: 0.5, button: 'middle', count: 2 });
  assert.deepEqual(I.makeClick(0.5, 0.5, { button: 'x', count: 3 }), { kind: 'pointer.click', x: 0.5, y: 0.5, button: 'left', count: 1 });
  assert.deepEqual(I.makeDown(0.1, 0.2, 'right'), { kind: 'pointer.down', x: 0.1, y: 0.2, button: 'right' });
  assert.deepEqual(I.makeUp(0.1, 0.2, 'bogus'), { kind: 'pointer.up', x: 0.1, y: 0.2, button: 'left' });
  assert.equal(I.makeScroll(0.5, 0.5, 0, 0), null);
  assert.equal(I.makeScroll(0.5, 0.5, 0.4, -0.3), null);
  assert.deepEqual(I.makeScroll(0.5, 0.5, 99, -99), { kind: 'pointer.scroll', x: 0.5, y: 0.5, delta_x: 20, delta_y: -20 });
  assert.equal(I.clampScroll(3.9), 3);
  assert.equal(I.clampScroll(-50), -20);
  const drag = I.makeDrag(0.1, 0.1, 0.9, 0.9);
  assert.deepEqual(drag, { kind: 'pointer.drag', from_x: 0.1, from_y: 0.1, to_x: 0.9, to_y: 0.9, duration_ms: 300 });
  assert.equal(I.makeDrag(0, 0, 1, 1, 1).duration_ms, 50);
  assert.equal(I.makeDrag(0, 0, 1, 1, 99999).duration_ms, 3000);
});

test('input: every builder output passes validateAction; validateAction rejects bad ones', () => {
  const samples = [
    I.makeMove(0.5, 0.5), I.makeClick(0.2, 0.3), I.makeDown(0.2, 0.3), I.makeUp(0.2, 0.3),
    I.makeScroll(0.5, 0.5, 0, -3), I.makeDrag(0.1, 0.2, 0.3, 0.4),
    I.makeKey('Enter'), I.makeKey('Tab', { modifiers: ['ControlLeft'] }),
    { kind: 'text', text: 'hello 世界\n' },
  ];
  for (const a of samples) assert.equal(I.validateAction(a), null, JSON.stringify(a));
  assert.equal(I.validateAction(null), 'action must be an object');
  assert.equal(I.validateAction([]), 'action must be an object');
  assert.equal(I.validateAction({ kind: 'nope' }), 'unknown kind');
  assert.equal(I.validateAction({ kind: 'pointer.move', x: 1.5, y: 0.5 }), 'move x/y out of range');
  assert.equal(I.validateAction({ kind: 'pointer.click', x: 0, y: 0, button: 'extra' }), 'bad button');
  assert.equal(I.validateAction({ kind: 'pointer.click', x: 0, y: 0, count: 3 }), 'bad count');
  assert.equal(I.validateAction({ kind: 'pointer.scroll', x: 0, y: 0, delta_x: 0, delta_y: 0 }), 'delta both zero');
  assert.equal(I.validateAction({ kind: 'pointer.scroll', x: 0, y: 0, delta_x: 21, delta_y: 0 }), 'delta out of range');
  assert.equal(I.validateAction({ kind: 'pointer.scroll', x: 0, y: 0, delta_x: 0.5, delta_y: 1 }), 'delta must be int');
  assert.equal(I.validateAction({ kind: 'pointer.drag', from_x: 0, from_y: 0, to_x: 1, to_y: 1, duration_ms: 49 }), 'duration_ms out of range');
  assert.equal(I.validateAction({ kind: 'key', code: 'Nope' }), 'unknown key code');
  assert.equal(I.validateAction({ kind: 'key', code: 'Enter', action: 'hold' }), 'bad key action');
  assert.equal(I.validateAction({ kind: 'key', code: 'Enter', modifiers: ['ShiftLeft', 'ShiftLeft'] }), 'duplicate modifier');
  assert.equal(I.validateAction({ kind: 'key', code: 'Enter', modifiers: ['AltLeft', 'AltLeft', 'AltLeft', 'AltLeft', 'AltLeft'] }), 'too many modifiers');
  assert.equal(I.validateAction({ kind: 'key', code: 'Enter', modifiers: ['HyperLeft'] }), 'bad modifier');
  assert.equal(I.validateAction({ kind: 'text', text: '' }), 'text length out of range');
  assert.equal(I.validateAction({ kind: 'text', text: 'a\u0000b' }), 'control char not allowed');
  assert.equal(I.validateAction({ kind: 'text', text: 'x'.repeat(1025) }), 'text length out of range');
  assert.equal(I.validateAction({ kind: 'text', text: 'x'.repeat(1024) }), null);
  assert.equal(I.validateAction({ kind: 'text', text: '汉字'.repeat(600) }), 'text length out of range'); // 1200 scalars
  assert.equal(I.validateAction({ kind: 'text', text: '😀'.repeat(1024) }), null); // 4096 bytes exactly at the cap
});

test('input: key builder, modifiers and resolveKeyCode (native vs TV D-pad fallback)', () => {
  assert.deepEqual(I.makeKey('Enter'), { kind: 'key', code: 'Enter', action: 'press' });
  assert.equal(I.makeKey('NotAKey'), null);
  assert.deepEqual(I.makeKey('Tab', { action: 'down', modifiers: ['ControlLeft', 'ControlLeft', 'Bogus', 'ShiftLeft'] }), {
    kind: 'key', code: 'Tab', action: 'down', modifiers: ['ControlLeft', 'ShiftLeft'],
  });
  assert.equal(I.makeKey('Tab', { action: 'weird' }).action, 'press');
  assert.equal(I.makeKey('Tab', { modifiers: ['ShiftLeft', 'ControlLeft', 'AltLeft', 'MetaLeft', 'ShiftLeft'] }).modifiers.length, 4);
  assert.deepEqual(I.modifierCodesFor({ ctrl: true, shift: true }), ['ControlLeft', 'ShiftLeft']);
  assert.deepEqual(I.modifiersFromEvent({ ctrlKey: true, metaKey: true }), ['ControlLeft', 'MetaLeft']);
  assert.deepEqual(I.mergeModifiers(['ShiftLeft'], { ctrl: true }), ['ShiftLeft', 'ControlLeft']);
  assert.deepEqual(I.mergeModifiers(['ShiftLeft'], { ctrl: true, alt: true, shift: true }), ['ShiftLeft', 'ControlLeft', 'AltLeft']);
  // every sticky modifier exists in MODIFIER_CODES
  assert.deepEqual(Object.keys(I.modifierCodesFor({ ctrl: 1, alt: 1, shift: 1, meta: 1 })).length, 4);

  const tvKeys = ['DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight', 'DpadCenter', 'Back', 'Home', 'Menu', 'Enter'];
  assert.equal(I.resolveKeyCode('ArrowUp', tvKeys), 'DpadUp');
  assert.equal(I.resolveKeyCode('Enter', tvKeys), 'Enter'); // direct hit wins
  assert.equal(I.resolveKeyCode('Escape', tvKeys), 'Back');
  assert.equal(I.resolveKeyCode(' ', tvKeys), null);
  const pcKeys = ['Enter', 'Tab', 'Escape', 'Backspace', 'Delete', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Space', 'F1', 'F12'];
  assert.equal(I.resolveKeyCode('ArrowUp', pcKeys), 'ArrowUp');
  assert.equal(I.resolveKeyCode(' ', pcKeys), 'Space');
  assert.equal(I.resolveKeyCode('F12', pcKeys), 'F12');
  assert.equal(I.resolveKeyCode('F13', pcKeys), null);
  assert.equal(I.resolveKeyCode('a', pcKeys), null);
  assert.equal(I.resolveKeyCode('Enter', []), null);
  assert.equal(I.resolveKeyCode('Enter', new Set(['Enter'])), 'Enter');
  // printableFromKey: no text for shortcuts
  assert.equal(I.printableFromKey('a', {}), 'a');
  assert.equal(I.printableFromKey('a', { ctrlKey: true }), null);
  assert.equal(I.printableFromKey('a', { metaKey: true }), null);
  assert.equal(I.printableFromKey('Enter', {}), null);
  assert.equal(I.printableFromKey('中', {}), '中');
  assert.equal(I.printableFromKey('\u0001', {}), null);
});

test('input: text sanitize / chunk / diff with sentinel', () => {
  assert.equal(I.sanitizeText('a\u0000b\u0007c\u007fd\u009fe\t\n'), 'abcde\t\n');
  assert.equal(I.utf8Length('汉a'), 4);
  // chunking by scalars and bytes, never splits code points
  const big = '汉字'.repeat(400); // 800 scalars, 2400 bytes
  assert.equal(I.chunkText(big).length, 1);
  const bigger = '汉字'.repeat(700); // 1400 scalars → 2 chunks
  const chunks = I.chunkText(bigger);
  assert.equal(chunks.length, 2);
  assert.equal(chunks[0].length, 1024);
  assert.equal(chunks.join(''), bigger);
  for (const c of chunks) assert.ok(I.utf8Length(c) <= 4096 && [...c].length <= 1024);
  const bytesChunks = I.chunkText('汉'.repeat(2000), { maxBytes: 4096, maxScalars: 1024 }); // 1366*3=4098 > 4096
  assert.equal(bytesChunks.length, 2);
  for (const c of bytesChunks) assert.ok(I.utf8Length(c) <= 4096);
  assert.equal(bytesChunks.join(''), '汉'.repeat(2000));
  // emoji surrogate pairs stay intact
  const emoji = '😀'.repeat(600);
  const eChunks = I.chunkText(emoji);
  assert.equal(eChunks.join(''), emoji);
  for (const c of eChunks) assert.ok([...c].length <= 1024 && I.utf8Length(c) <= 4096);
  assert.deepEqual(I.chunkText(''), []);

  assert.equal(I.withSentinel('hi'), I.TEXT_SENTINEL + 'hi');
  assert.equal(I.withSentinel(I.TEXT_SENTINEL + 'hi'), I.TEXT_SENTINEL + 'hi');
  assert.equal(I.stripSentinel(I.TEXT_SENTINEL + 'hi'), 'hi');
  assert.equal(I.stripSentinel('hi'), 'hi');

  // append
  let d = I.textDiff('', 'abc');
  assert.equal(d.unsupported, false);
  assert.equal(d.backspaces, 0);
  assert.deepEqual(d.actions, [{ kind: 'text', text: 'abc' }]);
  assert.equal(d.value, 'abc');
  // backspace then type (typing "abX" over "abc")
  d = I.textDiff('abc', 'abX');
  assert.equal(d.backspaces, 1);
  assert.deepEqual(d.actions.map((a) => a.kind), ['key', 'text']);
  assert.equal(d.actions[0].code, 'Backspace');
  assert.equal(d.inserted, 'X');
  // mid-string edit: "abc" → "aXc" → backspace 2, insert "Xc"
  d = I.textDiff('abc', 'aXc');
  assert.equal(d.backspaces, 2);
  assert.equal(d.inserted, 'Xc');
  // with sentinel in the field value
  d = I.textDiff(I.TEXT_SENTINEL + 'hi', I.TEXT_SENTINEL + 'hi!');
  assert.equal(d.backspaces, 0);
  assert.equal(d.inserted, '!');
  // identical → no actions, state unchanged
  d = I.textDiff('same', 'same');
  assert.deepEqual(d.actions, []);
  assert.equal(d.value, 'same');
  // backspace to empty
  d = I.textDiff('ab', '');
  assert.equal(d.backspaces, 2);
  assert.equal(d.inserted, '');
  assert.deepEqual(d.actions.map((a) => a.kind), ['key', 'key']);
  // TV (no backspace): pure append OK, edits unsupported and value reverts
  d = I.textDiff('ab', 'abc', { canBackspace: false });
  assert.equal(d.unsupported, false);
  assert.equal(d.inserted, 'c');
  d = I.textDiff('abc', 'abX', { canBackspace: false });
  assert.equal(d.unsupported, true);
  assert.equal(d.value, 'abc');
  assert.deepEqual(d.actions, []);
  d = I.textDiff('abc', 'ab', { canBackspace: false });
  assert.equal(d.unsupported, true);
});

test('input: scroll accumulator converts finger/wheel to integer notches with accumulate', () => {
  const a = I.createScrollAccumulator({ notchPx: 28 });
  assert.deepEqual(a.fromFinger(0, -14), { dx: 0, dy: 0 }); // half notch, not yet
  assert.deepEqual(a.fromFinger(0, -14), { dx: 0, dy: 1 }); // finger up → scroll down (+)
  assert.deepEqual(a.fromFinger(0, -280), { dx: 0, dy: 10 });
  assert.deepEqual(a.fromFinger(0, -2800), { dx: 0, dy: 20 }); // clamped per emit, remainder kept
  assert.deepEqual(a.fromFinger(0, -20), { dx: 0, dy: 20 });
  a.reset();
  assert.deepEqual(a.fromWheel(28, -56, 1), { dx: 1, dy: -2 });
  assert.deepEqual(a.fromWheel(0, 0), { dx: 0, dy: 0 });
  assert.equal(I.wheelUnitScale(0), 1);
  assert.equal(I.wheelUnitScale(1), 16);
  assert.equal(I.wheelUnitScale(2, 800), 800);
  assert.equal(I.wheelUnitScale(2, 50), 100);
});

test('input: pacer below relay 60/s token bucket', () => {
  const p = I.createPacer({ rate: 10, windowMs: 1000 });
  for (let i = 0; i < 10; i++) assert.equal(p.allow(1000 + i), true);
  assert.equal(p.allow(1050), false);
  assert.equal(p.used, 10);
  assert.equal(p.allow(1999), false);
  assert.equal(p.allow(2000), true);
  const real = I.createPacer();
  let n = 0;
  for (let i = 0; i < 100; i++) if (real.allow(5000 + i)) n++;
  assert.equal(n, 55);
});

test('input: capability gating (watch-only, pointer/keys/text, TV keys, default modes)', () => {
  const full = I.resolveInputPlan({
    input: {
      pointer: ['click', 'move', 'down', 'up', 'scroll', 'drag'],
      keys: ['Enter', 'Tab', 'Backspace', 'ArrowUp', 'DpadUp', 'DpadCenter', 'Back', 'Home', 'Menu'],
      key_injection: 'accessibility_nodes',
      text: 'accessibility',
    },
  });
  assert.equal(full.watchOnly, false);
  assert.equal(full.canClick && full.canMove && full.canDownUp && full.canDrag && full.canScroll, true);
  assert.equal(full.canKeys && full.canText && full.canBackspace, true);
  assert.deepEqual(full.missing, []);
  assert.deepEqual([...new Set(full.keys)], full.keys, 'keys dedup keeps order');

  // host with nothing → watch-only
  const none = I.resolveInputPlan({ input: {} });
  assert.equal(none.watchOnly, true);
  assert.deepEqual(none.missing, ['pointer', 'keys', 'text']);
  assert.equal(I.resolveInputPlan(null).watchOnly, true);
  assert.equal(I.resolveInputPlan({}).watchOnly, true);
  // keys with injection 'none' are not usable
  const noInj = I.resolveInputPlan({ input: { pointer: ['click'], keys: ['Enter'], key_injection: 'none', text: 'none' } });
  assert.equal(noInj.canKeys, false);
  assert.equal(noInj.canPointer, true);
  assert.equal(noInj.watchOnly, false);
  // undeclared pointer kinds / key names filtered out
  const junk = I.resolveInputPlan({ input: { pointer: ['teleport', 'click', 'click'], keys: ['Nope', 'DpadUp'], key_injection: 'adb', text: 'ime' } });
  assert.deepEqual(junk.pointer, ['click']);
  assert.deepEqual(junk.keys, ['DpadUp']);

  // TV: dpad only → allowed modes contain 'tv', default 'tv'
  const tvPlan = I.resolveInputPlan({ input: { pointer: [], keys: ['DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight', 'DpadCenter', 'Back', 'Home', 'Menu'], key_injection: 'accessibility', text: 'none' } });
  assert.deepEqual(I.allowedModes(tvPlan, 'android_tv'), ['tv']);
  assert.equal(I.defaultModeFor(tvPlan, 'android_tv'), 'tv');
  assert.deepEqual(I.tvKeysFor(tvPlan), ['DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight', 'DpadCenter', 'Back', 'Home', 'Menu']);
  // Windows: pointer move+click → touch + trackpad, default trackpad
  const plan = I.resolveInputPlan({ input: { pointer: ['click', 'move', 'down', 'up', 'scroll', 'drag'], keys: ['Enter', 'Backspace'], key_injection: 'sendinput', text: 'unicode' } });
  assert.deepEqual(I.allowedModes(plan, 'windows'), ['touch', 'trackpad']);
  assert.equal(I.defaultModeFor(plan, 'windows'), 'trackpad');
  // phone: touch only
  assert.equal(I.defaultModeFor(full, 'android_phone'), 'touch');
  assert.deepEqual([...I.tvKeysFor(tvPlan)].every((k) => KEY_CODES.includes(k)), true);
});
