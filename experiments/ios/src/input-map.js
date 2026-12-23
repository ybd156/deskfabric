// Pure input-mapping helpers for the iOS/PWA controller spike.
// No DOM access here: everything in this file is unit-tested under Node
// (see tests/input-map.test.mjs) and reused by src/app.js.
//
// Coordinate convention: every pointer coordinate passed to the mapper is
// already normalized to the *frame* (0..1 on both axes) via mapClientToFrame,
// so letterboxing of object-fit: contain is handled in exactly one place.

export const SENTINEL = '\u200b'; // zero-width space used by the hidden IME input trick

export function clamp01(v) {
  return v < 0 ? 0 : v > 1 ? 1 : v;
}

/** Letterbox geometry for drawing a frame with "contain" inside a CSS box. */
export function computeContainRect(boxW, boxH, frameW, frameH) {
  if (!(boxW > 0 && boxH > 0 && frameW > 0 && frameH > 0)) {
    return { scale: 1, dispW: boxW, dispH: boxH, offsetX: 0, offsetY: 0 };
  }
  const scale = Math.min(boxW / frameW, boxH / frameH);
  const dispW = frameW * scale;
  const dispH = frameH * scale;
  return { scale, dispW, dispH, offsetX: (boxW - dispW) / 2, offsetY: (boxH - dispH) / 2 };
}

/**
 * Map a client (CSS px) point to normalized frame coordinates.
 * rect: {left, top, width, height} of the canvas element.
 * Returns null when the point falls in the letterbox area (unless clamp=true).
 */
export function mapClientToFrame({ x, y, rect, frameWidth, frameHeight, clamp = false }) {
  if (!rect || !(frameWidth > 0) || !(frameHeight > 0)) return null;
  const { dispW, dispH, offsetX, offsetY } = computeContainRect(rect.width, rect.height, frameWidth, frameHeight);
  if (!(dispW > 0 && dispH > 0)) return null;
  let nx = (x - rect.left - offsetX) / dispW;
  let ny = (y - rect.top - offsetY) / dispH;
  if (clamp) {
    nx = clamp01(nx);
    ny = clamp01(ny);
  } else if (nx < -1e-9 || nx > 1 + 1e-9 || ny < -1e-9 || ny > 1 + 1e-9) {
    return null;
  }
  return { x: clamp01(nx), y: clamp01(ny) };
}

/** Normalize a DOM wheel event delta to CSS pixels. */
export function wheelToScroll(deltaX, deltaY, deltaMode = 0, { lineHeight = 16, pageHeight = 800 } = {}) {
  const k = deltaMode === 1 ? lineHeight : deltaMode === 2 ? pageHeight : 1;
  return { dx: Math.round((deltaX || 0) * k), dy: Math.round((deltaY || 0) * k) };
}

/**
 * Exponential reconnect backoff with jitter, aligned with PROTOCOL.md §8:
 * 0.5, 1, 2, 4, 8 s then capped at 10 s, ±20% jitter. attempt is 0-based and
 * `random` is a uniform [0,1) source (Math.random in production, fixed in tests).
 */
export function reconnectDelay(attempt, random = 0.5, { baseMs = 500, maxMs = 10000, jitter = 0.2 } = {}) {
  const exp = Math.min(maxMs, baseMs * 2 ** Math.max(0, attempt));
  const r = Math.min(1, Math.max(0, random));
  const jittered = exp * (1 - jitter + 2 * jitter * r);
  return Math.round(Math.min(maxMs, Math.max(0, jittered)));
}

const MODIFIER_KEYS = new Set(['Control', 'Alt', 'Shift', 'Meta', 'CapsLock', 'Fn']);
const UNUSABLE_KEYS = new Set(['Dead', 'Unidentified', 'Process', 'AltGraph']);

export function isModifierKey(key) {
  return MODIFIER_KEYS.has(key);
}

/**
 * Convert a KeyboardEvent-like object into a protocol key action.
 * Returns null for pure modifier keys (tracked by the sticky-modifier toolbar)
 * and for keys that carry no usable identity.
 */
export function keyToAction(ev) {
  if (!ev || typeof ev.key !== 'string' || ev.key === '') return null;
  if (UNUSABLE_KEYS.has(ev.key) || MODIFIER_KEYS.has(ev.key)) return null;
  return {
    type: 'key',
    key: ev.key,
    code: ev.code || '',
    action: ev.type === 'keyup' ? 'up' : 'down',
    repeat: !!ev.repeat,
    modifiers: {
      ctrl: !!ev.ctrlKey,
      alt: !!ev.altKey,
      shift: !!ev.shiftKey,
      meta: !!ev.metaKey,
    },
  };
}

/** Merge one-shot sticky modifiers from the on-screen toolbar into a key action. */
export function mergeModifiers(mods, sticky = {}) {
  return {
    ctrl: !!(mods && mods.ctrl) || !!sticky.ctrl,
    alt: !!(mods && mods.alt) || !!sticky.alt,
    shift: !!(mods && mods.shift) || !!sticky.shift,
    meta: !!(mods && mods.meta) || !!sticky.meta,
  };
}

export function emptySticky() {
  return { ctrl: false, alt: false, shift: false, meta: false };
}

/**
 * Sentinel-input diffing (iOS soft keyboard cannot expose raw keydown for
 * printable text). The hidden input always starts with SENTINEL; this turns
 * a value transition into text / backspace actions. Operates on code points
 * so surrogate pairs (emoji) are never split.
 *
 * Returns: Array<{type:'text', text:string} | {type:'backspace'}>
 */
export function diffTextInput(prevValue, nextValue) {
  const a = Array.from(String(prevValue ?? '').split(SENTINEL).join(''));
  const b = Array.from(String(nextValue ?? '').split(SENTINEL).join(''));
  if (a.length === b.length && a.every((ch, i) => ch === b[i])) return [];

  let p = 0;
  while (p < a.length && p < b.length && a[p] === b[p]) p++;
  let s = 0;
  while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++;

  const removed = a.length - p - s;
  const inserted = b.slice(p, b.length - s).join('');
  const out = [];
  for (let i = 0; i < removed; i++) out.push({ type: 'backspace' });
  if (inserted) out.push({ type: 'text', text: inserted });
  return out;
}

/**
 * Pointer gesture state machine.
 *
 * Modes:
 *  - 'direct'   : absolute touch/mouse. tap=left click, drag=down/move/up,
 *                 two-finger slide=scroll, two-finger tap=right click,
 *                 long-press=right click (app triggers via longPress(id, t)).
 *  - 'trackpad' : relative finger movement (mouse-like), tap=left click at
 *                 current cursor, two-finger slide=scroll, long-press=right click.
 *                 Mouse/pen pointers always use 'direct' semantics.
 *  - 'tv'       : mapper is bypassed by the app (D-pad buttons only).
 *
 * All events passed in: {id, x, y, t, pointerType} with x,y normalized 0..1.
 * Returned actions:
 *  {type:'pointer', action:'down'|'move'|'up', x?, y?, dx?, dy?, relative?, button, cancel?}
 *  {type:'click', x:number|null, y:number|null, button:'left'|'right', count:1|2, longPress?}
 *  {type:'scroll', dx, dy}   (normalized frame units, positive = content scrolls down/right)
 */
export function createInputMapper(options = {}) {
  const cfg = {
    mode: options.mode || 'direct',
    slop: options.slop ?? 0.02,
    doubleTapSlop: options.doubleTapSlop ?? 0.04,
    tapTimeoutMs: options.tapTimeoutMs ?? 300,
    longPressMs: options.longPressMs ?? 550,
    trackpadGain: options.trackpadGain ?? 1.0,
  };

  let gesture = null;
  let lastTap = null;
  let nextButton = 'left';
  let suppress = false; // swallow remaining fingers after a two-finger gesture
  const active = new Map();

  const dist = (ax, ay, bx, by) => Math.hypot(ax - bx, ay - by);
  const centroid = () => {
    let sx = 0;
    let sy = 0;
    for (const p of active.values()) {
      sx += p.x;
      sy += p.y;
    }
    const n = active.size || 1;
    return { x: sx / n, y: sy / n };
  };
  function pointerDown(p) {
    const out = [];
    if (suppress) {
      active.set(p.id, { x: p.x, y: p.y, t: p.t });
      return out;
    }
    active.set(p.id, { x: p.x, y: p.y, t: p.t });

    if (active.size === 1) {
      const trackpad = cfg.mode === 'trackpad' && p.pointerType !== 'mouse';
      gesture = {
        kind: trackpad ? 'trackpad' : 'single',
        id: p.id,
        x0: p.x,
        y0: p.y,
        t0: p.t ?? 0,
        moved: false,
        downSent: false,
        button: nextButton,
        longPressFired: false,
        lastX: p.x,
        lastY: p.y,
      };
      nextButton = 'left';
    } else if (active.size === 2 && gesture) {
      if (gesture.kind === 'single' && gesture.downSent) {
        const prev = active.get(gesture.id);
        out.push({ type: 'pointer', action: 'up', x: prev ? prev.x : gesture.x0, y: prev ? prev.y : gesture.y0, button: gesture.button, cancel: true });
      }
      const c = centroid();
      gesture = { kind: 'two', t0: p.t ?? 0, c0: c, last: c, scrolled: false, tapButton: 'right' };
    }
    return out;
  }

  function pointerMove(p) {
    const out = [];
    if (suppress) return out;
    if (!active.has(p.id)) {
      // Mouse hover without a button is handled by the app as an absolute move.
      return out;
    }
    active.set(p.id, { x: p.x, y: p.y, t: p.t });

    if (!gesture) return out;

    if (gesture.kind === 'two') {
      const c = centroid();
      if (!gesture.scrolled) {
        if (dist(c.x, c.y, gesture.c0.x, gesture.c0.y) > cfg.slop) gesture.scrolled = true;
        else return out;
      }
      const dx = -(c.x - gesture.last.x);
      const dy = -(c.y - gesture.last.y);
      gesture.last = c;
      if (dx !== 0 || dy !== 0) out.push({ type: 'scroll', dx, dy, relative: true });
      return out;
    }

    if (gesture.id !== p.id || gesture.longPressFired) return out;

    if (gesture.kind === 'trackpad') {
      if (!gesture.moved) {
        if (dist(p.x, p.y, gesture.x0, gesture.y0) <= cfg.slop) return out;
        gesture.moved = true;
      }
      const dx = (p.x - gesture.lastX) * cfg.trackpadGain;
      const dy = (p.y - gesture.lastY) * cfg.trackpadGain;
      gesture.lastX = p.x;
      gesture.lastY = p.y;
      if (dx !== 0 || dy !== 0) out.push({ type: 'pointer', action: 'move', x: null, y: null, dx, dy, relative: true, button: gesture.button });
      return out;
    }

    // direct single-pointer
    if (!gesture.moved) {
      if (dist(p.x, p.y, gesture.x0, gesture.y0) <= cfg.slop) return out;
      gesture.moved = true;
    }
    if (!gesture.downSent) {
      gesture.downSent = true;
      out.push({ type: 'pointer', action: 'down', x: gesture.x0, y: gesture.y0, button: gesture.button });
    }
    out.push({ type: 'pointer', action: 'move', x: p.x, y: p.y, button: gesture.button });
    return out;
  }

  function pointerUp(p) {
    const out = [];
    if (suppress) {
      active.delete(p.id);
      if (active.size === 0) suppress = false;
      return out;
    }
    if (!active.has(p.id)) return out;
    active.set(p.id, { x: p.x, y: p.y, t: p.t });

    if (!gesture) {
      active.delete(p.id);
      return out;
    }

    if (gesture.kind === 'two') {
      const total = active.size;
      if (gesture.scrolled) {
        active.delete(p.id);
        if (active.size < 2 || total < 2) {
          gesture = null;
          if (active.size > 0) suppress = true;
        }
        return out;
      }
      // two-finger tap (only judged while both fingers were down)
      if (total >= 2) {
        const duration = (p.t ?? 0) - gesture.t0;
        if (duration <= cfg.tapTimeoutMs) {
          out.push({ type: 'click', x: gesture.c0.x, y: gesture.c0.y, button: gesture.tapButton, count: 1 });
        }
        active.delete(p.id);
        gesture = null;
        suppress = active.size > 0;
        lastTap = null;
        return out;
      }
      active.delete(p.id);
      return out;
    }

    if (gesture.id !== p.id) {
      active.delete(p.id);
      return out;
    }

    const g = gesture;
    if (g.longPressFired) {
      gesture = null;
      active.delete(p.id);
      lastTap = null;
      return out;
    }

    if (g.moved) {
      if (g.kind === 'single' && g.downSent) {
        out.push({ type: 'pointer', action: 'up', x: p.x, y: p.y, button: g.button });
      }
      gesture = null;
      active.delete(p.id);
      lastTap = null;
      return out;
    }

    // Tap: emit a click on release. Double tap is reported as count=2.
    const x = g.kind === 'trackpad' ? null : g.x0;
    const y = g.kind === 'trackpad' ? null : g.y0;
    const t = p.t ?? 0;
    let count = 1;
    const tapDist = lastTap ? Math.hypot((x ?? 0) - (lastTap.x ?? 0), (y ?? 0) - (lastTap.y ?? 0)) : Infinity;
    if (lastTap && lastTap.button === g.button && t - lastTap.t <= cfg.tapTimeoutMs && tapDist <= cfg.doubleTapSlop) {
      count = 2;
      lastTap = null;
    } else {
      lastTap = { x, y, t, button: g.button };
    }
    out.push({ type: 'click', x, y, button: g.button, count });
    gesture = null;
    active.delete(p.id);
    return out;
  }

  function pointerCancel(p) {
    const out = [];
    const g = gesture;
    active.delete(p.id);
    if (g && g.id === p.id && g.kind === 'single' && g.downSent) {
      out.push({ type: 'pointer', action: 'up', x: p.x, y: p.y, button: g.button, cancel: true });
    }
    if (g && g.kind === 'two') {
      gesture = null;
      suppress = active.size > 0;
    } else if (g && g.id === p.id) {
      gesture = null;
      lastTap = null;
    }
    if (active.size === 0) suppress = false;
    return out;
  }

  /** App calls this from a timer after cfg.longPressMs of stillness. */
  function longPress(id, t = 0) {
    if (suppress || !gesture) return [];
    if (gesture.id !== id) return [];
    if (gesture.kind !== 'single' && gesture.kind !== 'trackpad') return [];
    if (gesture.moved || gesture.longPressFired || active.size !== 1) return [];
    gesture.longPressFired = true;
    if (gesture.kind === 'trackpad') {
      return [{ type: 'click', x: null, y: null, button: 'right', count: 1, longPress: true }];
    }
    return [{ type: 'click', x: gesture.x0, y: gesture.y0, button: 'right', count: 1, longPress: true }];
  }

  function reset() {
    gesture = null;
    lastTap = null;
    suppress = false;
    nextButton = 'left';
    active.clear();
  }

  return {
    pointerDown,
    pointerMove,
    pointerUp,
    pointerCancel,
    longPress,
    reset,
    setMode(mode) {
      cfg.mode = mode;
      reset();
    },
    getMode() {
      return cfg.mode;
    },
    setThresholds(next = {}) {
      if (typeof next.slop === 'number') cfg.slop = next.slop;
      if (typeof next.doubleTapSlop === 'number') cfg.doubleTapSlop = next.doubleTapSlop;
      if (typeof next.tapTimeoutMs === 'number') cfg.tapTimeoutMs = next.tapTimeoutMs;
      if (typeof next.longPressMs === 'number') cfg.longPressMs = next.longPressMs;
      if (typeof next.trackpadGain === 'number') cfg.trackpadGain = next.trackpadGain;
    },
    setNextButton(button) {
      nextButton = button === 'right' ? 'right' : 'left';
    },
    getTouchActivity() {
      return { activePointers: active.size, suppressed: suppress };
    },
    dumpState() {
      return { ...cfg, gesture, lastTap, nextButton, suppress };
    },
  };
}
