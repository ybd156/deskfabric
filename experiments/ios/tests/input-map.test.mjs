import test from 'node:test';
import assert from 'node:assert/strict';

import {
  SENTINEL,
  computeContainRect,
  mapClientToFrame,
  wheelToScroll,
  reconnectDelay,
  keyToAction,
  mergeModifiers,
  emptySticky,
  diffTextInput,
  createInputMapper,
} from '../src/input-map.js';

const approx = (a, b, eps = 1e-6) => assert.ok(Math.abs(a - b) <= eps, `${a} != ${b}`);

test('computeContainRect: landscape box with pillar bars', () => {
  const r = computeContainRect(1000, 500, 1280, 720);
  approx(r.scale, 500 / 720);
  approx(r.dispW, 1280 * (500 / 720));
  approx(r.dispH, 500);
  approx(r.offsetX, (1000 - 1280 * (500 / 720)) / 2);
  approx(r.offsetY, 0);
});

test('mapClientToFrame: letterbox areas return null, center is 0.5/0.5, clamp works', () => {
  const rect = { left: 0, top: 100, width: 1000, height: 500 };
  // frame is 16:9 inside a 2:1 box -> 55.56px pillarbox on each side
  assert.equal(mapClientToFrame({ x: 10, y: 350, rect, frameWidth: 1280, frameHeight: 720 }), null);
  const center = mapClientToFrame({ x: 500, y: 350, rect, frameWidth: 1280, frameHeight: 720 });
  approx(center.x, 0.5);
  approx(center.y, 0.5);
  const leftEdge = mapClientToFrame({ x: (1000 - 1280 * (500 / 720)) / 2, y: 350, rect, frameWidth: 1280, frameHeight: 720 });
  approx(leftEdge.x, 0, 1e-9);
  const clamped = mapClientToFrame({ x: -50, y: 0, rect, frameWidth: 1280, frameHeight: 720, clamp: true });
  assert.deepEqual(clamped, { x: 0, y: 0 });
});

test('mapClientToFrame: portrait box letterboxes top and bottom', () => {
  const rect = { left: 0, top: 0, width: 390, height: 600 };
  const dispH = 720 * (390 / 1280);
  const offY = (600 - dispH) / 2;
  assert.equal(mapClientToFrame({ x: 195, y: 10, rect, frameWidth: 1280, frameHeight: 720 }), null);
  const p = mapClientToFrame({ x: 195, y: offY + dispH / 2, rect, frameWidth: 1280, frameHeight: 720 });
  approx(p.x, 0.5);
  approx(p.y, 0.5);
  assert.equal(mapClientToFrame({ x: 195, y: 10, rect, frameWidth: 0, frameHeight: 720 }), null);
});

test('wheelToScroll converts pixels, lines and pages', () => {
  assert.deepEqual(wheelToScroll(10, -20, 0), { dx: 10, dy: -20 });
  assert.deepEqual(wheelToScroll(0, 3, 1), { dx: 0, dy: 48 });
  assert.deepEqual(wheelToScroll(0, -2, 2), { dx: 0, dy: -1600 });
});

test('reconnectDelay: exponential, capped, jittered deterministically', () => {
  assert.equal(reconnectDelay(0, 0.5), 500);
  assert.equal(reconnectDelay(1, 0.5), 1000);
  assert.equal(reconnectDelay(2, 0.5), 2000);
  assert.equal(reconnectDelay(3, 0.5), 4000);
  assert.equal(reconnectDelay(4, 0.5), 8000);
  assert.equal(reconnectDelay(10, 0.5), 10000); // capped at 10 s (PROTOCOL §8)
  assert.equal(reconnectDelay(4, 0), 6400); // -20% jitter
  assert.equal(reconnectDelay(4, 1), 9600); // +20% jitter
  assert.equal(reconnectDelay(10, 1), 10000); // jitter never exceeds the cap
});

test('keyToAction: named keys, printable keys, modifiers ignored, keyup preserved', () => {
  const up = keyToAction({ type: 'keydown', key: 'ArrowUp', code: 'ArrowUp', shiftKey: true });
  assert.equal(up.type, 'key');
  assert.equal(up.key, 'ArrowUp');
  assert.equal(up.action, 'down');
  assert.equal(up.modifiers.shift, true);
  assert.equal(keyToAction({ type: 'keyup', key: 'a', code: 'KeyA' }).action, 'up');
  assert.equal(keyToAction({ type: 'keydown', key: 'Control', code: 'ControlLeft' }), null);
  assert.equal(keyToAction({ type: 'keydown', key: 'Meta', code: 'MetaLeft' }), null);
  assert.equal(keyToAction({ type: 'keydown', key: 'Unidentified', code: '' }), null);
  assert.equal(keyToAction({ type: 'keydown', key: 'Enter', code: 'Enter', metaKey: true }).modifiers.meta, true);
});

test('mergeModifiers applies one-shot sticky keys', () => {
  const mods = mergeModifiers({ ctrl: false, alt: false, shift: false, meta: false }, { ctrl: true });
  assert.deepEqual(mods, { ctrl: true, alt: false, shift: false, meta: false });
  assert.deepEqual(emptySticky(), { ctrl: false, alt: false, shift: false, meta: false });
});

test('diffTextInput: append, delete, sentinel backspace, replace, paste, astral chars', () => {
  assert.deepEqual(diffTextInput(SENTINEL, SENTINEL + 'a'), [{ type: 'text', text: 'a' }]);
  assert.deepEqual(diffTextInput(SENTINEL + 'abc', SENTINEL + 'abcd'), [{ type: 'text', text: 'd' }]);
  assert.deepEqual(diffTextInput(SENTINEL + 'abc', SENTINEL + 'ab'), [{ type: 'backspace' }]);
  // Deleting when the visible text is empty still yields a Backspace thanks to the sentinel.
  assert.deepEqual(diffTextInput(SENTINEL + 'a', SENTINEL), [{ type: 'backspace' }]);
  // IME / paste replacement in the middle.
  assert.deepEqual(diffTextInput(SENTINEL + 'abc', SENTINEL + 'axyc'), [{ type: 'backspace' }, { type: 'text', text: 'xy' }]);
  // Replacing "b" with "XY" is (delete 1, insert 2).
  assert.deepEqual(diffTextInput(SENTINEL + 'abc', SENTINEL + 'aXYc'), [{ type: 'backspace' }, { type: 'text', text: 'XY' }]);
  // Appending at the end of a line.
  assert.deepEqual(diffTextInput(SENTINEL + 'ab', SENTINEL + 'abXY'), [{ type: 'text', text: 'XY' }]);
  // Whole-line paste.
  assert.deepEqual(diffTextInput(SENTINEL, SENTINEL + '你好世界'), [{ type: 'text', text: '你好世界' }]);
  // Astral characters count as one code point.
  assert.deepEqual(diffTextInput(SENTINEL + '😀', SENTINEL), [{ type: 'backspace' }]);
  assert.deepEqual(diffTextInput(SENTINEL + '😀😀', SENTINEL + '😀'), [{ type: 'backspace' }]);
  // No change.
  assert.deepEqual(diffTextInput(SENTINEL + 'x', SENTINEL + 'x'), []);
});

test('mapper direct: tap, double tap (time + distance), next-button right click', () => {
  const m = createInputMapper({ mode: 'direct' });
  let ev = m.pointerDown({ id: 1, x: 0.5, y: 0.5, t: 1000, pointerType: 'touch' });
  assert.deepEqual(ev, []);
  ev = m.pointerUp({ id: 1, x: 0.5, y: 0.5, t: 1080, pointerType: 'touch' });
  assert.deepEqual(ev, [{ type: 'click', x: 0.5, y: 0.5, button: 'left', count: 1 }]);

  // Second tap within 300ms at same spot -> count 2 (reported once, no extra count 1).
  ev = m.pointerDown({ id: 2, x: 0.5, y: 0.5, t: 1200 });
  assert.deepEqual(ev, []);
  ev = m.pointerUp({ id: 2, x: 0.5, y: 0.5, t: 1250 });
  assert.deepEqual(ev, [{ type: 'click', x: 0.5, y: 0.5, button: 'left', count: 2 }]);

  // Third tap becomes a fresh single click.
  m.pointerDown({ id: 3, x: 0.5, y: 0.5, t: 1300 });
  ev = m.pointerUp({ id: 3, x: 0.5, y: 0.5, t: 1320 });
  assert.equal(ev[0].count, 1);

  // Too far apart -> not a double tap.
  m.pointerDown({ id: 4, x: 0.5, y: 0.5, t: 1400 });
  m.pointerUp({ id: 4, x: 0.5, y: 0.5, t: 1420 });
  m.pointerDown({ id: 5, x: 0.8, y: 0.5, t: 1450 });
  ev = m.pointerUp({ id: 5, x: 0.8, y: 0.5, t: 1470 });
  assert.equal(ev[0].count, 1);

  // Too late -> not a double tap.
  m.pointerDown({ id: 6, x: 0.8, y: 0.5, t: 2000 });
  m.pointerUp({ id: 6, x: 0.8, y: 0.5, t: 2020 });
  m.pointerDown({ id: 7, x: 0.8, y: 0.5, t: 2400 });
  ev = m.pointerUp({ id: 7, x: 0.8, y: 0.5, t: 2420 });
  assert.equal(ev[0].count, 1);

  // One-shot right button.
  m.setNextButton('right');
  m.pointerDown({ id: 8, x: 0.2, y: 0.2, t: 3000 });
  ev = m.pointerUp({ id: 8, x: 0.2, y: 0.2, t: 3020 });
  assert.deepEqual(ev, [{ type: 'click', x: 0.2, y: 0.2, button: 'right', count: 1 }]);
  m.pointerDown({ id: 9, x: 0.2, y: 0.2, t: 3200 });
  ev = m.pointerUp({ id: 9, x: 0.2, y: 0.2, t: 3220 });
  assert.equal(ev[0].button, 'left');
});

test('mapper direct: drag emits down at start, moves, up; tiny jitter stays a tap', () => {
  const m = createInputMapper({ mode: 'direct', slop: 0.02 });
  assert.deepEqual(m.pointerDown({ id: 1, x: 0.2, y: 0.2, t: 0 }), []);
  assert.deepEqual(m.pointerMove({ id: 1, x: 0.205, y: 0.2, t: 10 }), []); // below slop
  let ev = m.pointerMove({ id: 1, x: 0.3, y: 0.2, t: 20 });
  assert.deepEqual(ev, [
    { type: 'pointer', action: 'down', x: 0.2, y: 0.2, button: 'left' },
    { type: 'pointer', action: 'move', x: 0.3, y: 0.2, button: 'left' },
  ]);
  ev = m.pointerMove({ id: 1, x: 0.35, y: 0.25, t: 30 });
  assert.deepEqual(ev, [{ type: 'pointer', action: 'move', x: 0.35, y: 0.25, button: 'left' }]);
  ev = m.pointerUp({ id: 1, x: 0.4, y: 0.25, t: 40 });
  assert.deepEqual(ev, [{ type: 'pointer', action: 'up', x: 0.4, y: 0.25, button: 'left' }]);

  // Jitter below slop is still a click.
  m.pointerDown({ id: 2, x: 0.5, y: 0.5, t: 100 });
  m.pointerMove({ id: 2, x: 0.505, y: 0.505, t: 110 });
  ev = m.pointerUp({ id: 2, x: 0.505, y: 0.505, t: 120 });
  assert.deepEqual(ev, [{ type: 'click', x: 0.5, y: 0.5, button: 'left', count: 1 }]);
});

test('mapper direct: long press emits right click and swallows the tap', () => {
  const m = createInputMapper({ mode: 'direct' });
  m.pointerDown({ id: 1, x: 0.6, y: 0.4, t: 100 });
  assert.deepEqual(m.longPress(1, 700), [{ type: 'click', x: 0.6, y: 0.4, button: 'right', count: 1, longPress: true }]);
  assert.deepEqual(m.longPress(1, 710), []);
  assert.deepEqual(m.pointerUp({ id: 1, x: 0.6, y: 0.4, t: 800 }), []);
  // After release the next tap works normally again.
  m.pointerDown({ id: 2, x: 0.6, y: 0.4, t: 1000 });
  assert.equal(m.pointerUp({ id: 2, x: 0.6, y: 0.4, t: 1020 })[0].button, 'left');

  // A moving finger is not a long press any more.
  m.pointerDown({ id: 3, x: 0.2, y: 0.2, t: 2000 });
  m.pointerMove({ id: 3, x: 0.3, y: 0.2, t: 2050 });
  assert.deepEqual(m.longPress(3, 2600), []);
});

test('mapper direct: two-finger slide scrolls (finger up => positive dy) and never clicks', () => {
  const m = createInputMapper({ mode: 'direct', slop: 0.02 });
  m.pointerDown({ id: 1, x: 0.5, y: 0.5, t: 0 });
  assert.deepEqual(m.pointerDown({ id: 2, x: 0.5, y: 0.6, t: 10 }), []);
  // finger 1 moves up by 0.05 -> centroid moves from 0.55 to 0.525 => dy = +0.025
  let ev = m.pointerMove({ id: 1, x: 0.5, y: 0.45, t: 20 });
  assert.equal(ev.length, 1);
  assert.equal(ev[0].type, 'scroll');
  approx(ev[0].dx, 0);
  approx(ev[0].dy, 0.025);
  // finger 2 moves up too -> centroid 0.425 => dy = +0.1
  ev = m.pointerMove({ id: 2, x: 0.5, y: 0.4, t: 30 });
  approx(ev[0].dy, 0.1);
  // Lifting fingers produces no click.
  assert.deepEqual(m.pointerUp({ id: 1, x: 0.5, y: 0.45, t: 40 }), []);
  assert.deepEqual(m.pointerUp({ id: 2, x: 0.5, y: 0.4, t: 50 }), []);
  // Following single tap still works.
  m.pointerDown({ id: 3, x: 0.3, y: 0.3, t: 500 });
  const ev2 = m.pointerUp({ id: 3, x: 0.3, y: 0.3, t: 520 });
  assert.deepEqual(ev2, [{ type: 'click', x: 0.3, y: 0.3, button: 'left', count: 1 }]);
});

test('mapper direct: two-finger tap is a right click', () => {
  const m = createInputMapper({ mode: 'direct' });
  m.pointerDown({ id: 1, x: 0.4, y: 0.4, t: 100 });
  m.pointerDown({ id: 2, x: 0.6, y: 0.4, t: 110 });
  let ev = m.pointerUp({ id: 1, x: 0.4, y: 0.4, t: 180 });
  assert.equal(ev.length, 1);
  assert.equal(ev[0].type, 'click');
  assert.equal(ev[0].button, 'right');
  approx(ev[0].x, 0.5);
  approx(ev[0].y, 0.4);
  // Second finger lifting is swallowed.
  assert.deepEqual(m.pointerUp({ id: 2, x: 0.6, y: 0.4, t: 190 }), []);
  assert.equal(m.getTouchActivity().activePointers, 0);
});

test('mapper direct: second finger during a drag cancels the drag before scrolling', () => {
  const m = createInputMapper({ mode: 'direct' });
  m.pointerDown({ id: 1, x: 0.2, y: 0.2, t: 0 });
  const started = m.pointerMove({ id: 1, x: 0.3, y: 0.2, t: 10 });
  assert.equal(started[0].action, 'down');
  const ev = m.pointerDown({ id: 2, x: 0.6, y: 0.2, t: 20 });
  assert.deepEqual(ev, [{ type: 'pointer', action: 'up', x: 0.3, y: 0.2, button: 'left', cancel: true }]);
  const ev2 = m.pointerMove({ id: 2, x: 0.6, y: 0.28, t: 30 });
  assert.equal(ev2[0].type, 'scroll');
  // Both fingers lift -> suppressed; the first lift after a scroll must not click.
  m.pointerUp({ id: 1, x: 0.3, y: 0.2, t: 40 });
  assert.deepEqual(m.pointerUp({ id: 2, x: 0.6, y: 0.28, t: 50 }), []);
});

test('mapper: pointercancel ends a drag with a cancel up and clears state', () => {
  const m = createInputMapper({ mode: 'direct' });
  m.pointerDown({ id: 1, x: 0.2, y: 0.2, t: 0 });
  m.pointerMove({ id: 1, x: 0.3, y: 0.2, t: 10 });
  const ev = m.pointerCancel({ id: 1, x: 0.3, y: 0.2, t: 20 });
  assert.deepEqual(ev, [{ type: 'pointer', action: 'up', x: 0.3, y: 0.2, button: 'left', cancel: true }]);
  assert.equal(m.getTouchActivity().activePointers, 0);
  // Fresh tap afterwards works.
  m.pointerDown({ id: 2, x: 0.5, y: 0.5, t: 300 });
  assert.equal(m.pointerUp({ id: 2, x: 0.5, y: 0.5, t: 320 })[0].type, 'click');
});

test('mapper trackpad: relative moves, click has no absolute coords, double tap count 2', () => {
  const m = createInputMapper({ mode: 'trackpad', slop: 0.02, trackpadGain: 1.5 });
  m.pointerDown({ id: 1, x: 0.5, y: 0.5, t: 0, pointerType: 'touch' });
  assert.deepEqual(m.pointerMove({ id: 1, x: 0.505, y: 0.5, t: 10, pointerType: 'touch' }), []);
  let ev = m.pointerMove({ id: 1, x: 0.52, y: 0.5, t: 20, pointerType: 'touch' });
  assert.equal(ev.length, 1);
  assert.equal(ev[0].type, 'pointer');
  assert.equal(ev[0].relative, true);
  assert.equal(ev[0].x, null);
  approx(ev[0].dx, 0.03); // 0.02 * gain 1.5
  approx(ev[0].dy, 0);
  ev = m.pointerMove({ id: 1, x: 0.54, y: 0.51, t: 30, pointerType: 'touch' });
  approx(ev[0].dx, 0.03);
  approx(ev[0].dy, 0.015);
  assert.deepEqual(m.pointerUp({ id: 1, x: 0.54, y: 0.51, t: 40, pointerType: 'touch' }), []);

  // Tap without movement -> left click with null coords.
  m.pointerDown({ id: 2, x: 0.3, y: 0.3, t: 1000, pointerType: 'touch' });
  ev = m.pointerUp({ id: 2, x: 0.3, y: 0.3, t: 1050, pointerType: 'touch' });
  assert.deepEqual(ev, [{ type: 'click', x: null, y: null, button: 'left', count: 1 }]);
  // Double tap.
  m.pointerDown({ id: 3, x: 0.3, y: 0.3, t: 1200, pointerType: 'touch' });
  ev = m.pointerUp({ id: 3, x: 0.3, y: 0.3, t: 1230, pointerType: 'touch' });
  assert.equal(ev[0].count, 2);

  // A mouse pointer in trackpad mode falls back to direct absolute semantics.
  m.pointerDown({ id: 4, x: 0.1, y: 0.1, t: 2000, pointerType: 'mouse' });
  const drag = m.pointerMove({ id: 4, x: 0.4, y: 0.1, t: 2010, pointerType: 'mouse' });
  assert.equal(drag[0].action, 'down');
  assert.equal(drag[0].x, 0.1);
  const up = m.pointerUp({ id: 4, x: 0.4, y: 0.1, t: 2020, pointerType: 'mouse' });
  assert.equal(up[0].action, 'up');
});

test('mapper: long press in trackpad mode is a right click at current cursor (null coords)', () => {
  const m = createInputMapper({ mode: 'trackpad' });
  m.pointerDown({ id: 1, x: 0.5, y: 0.5, t: 0, pointerType: 'touch' });
  const ev = m.longPress(1, 600);
  assert.deepEqual(ev, [{ type: 'click', x: null, y: null, button: 'right', count: 1, longPress: true }]);
  assert.deepEqual(m.pointerUp({ id: 1, x: 0.5, y: 0.5, t: 700, pointerType: 'touch' }), []);
});

test('mapper: setMode and reset clear in-flight gestures', () => {
  const m = createInputMapper({ mode: 'direct' });
  m.pointerDown({ id: 1, x: 0.5, y: 0.5, t: 0 });
  m.pointerMove({ id: 1, x: 0.7, y: 0.5, t: 10 });
  m.setMode('trackpad');
  assert.equal(m.getTouchActivity().activePointers, 0);
  assert.equal(m.getMode(), 'trackpad');
  // Stale pointer-up after reset is ignored.
  assert.deepEqual(m.pointerUp({ id: 1, x: 0.7, y: 0.5, t: 20 }), []);
});
