// Controller input mapping & validation (docs/PROTOCOL.md §6, v1).
// Pure module: turns user gestures / key events into protocol `input` actions.
// Every builder returns null (or an error from validateAction) rather than
// emitting an action the relay would reject.

import { KEY_CODES, MODIFIER_CODES, STICKY_MODIFIER_CODES, TEXT_MAX_SCALARS, TEXT_MAX_BYTES, SCROLL_LIMIT, DRAG_DURATION_MIN, DRAG_DURATION_MAX, INPUT_RATE } from './protocol.js?v=20261224e';
import { clamp01Round } from './frame.js?v=20261224e';

export const TEXT_SENTINEL = '\u200b'; // zero-width space; anchors soft-keyboard editing at the end
export const TAP_SLOP_PX = 10;
export const DOUBLE_TAP_MS = 260;
export const LONG_PRESS_MS = 550;
export const MOVE_THROTTLE_MS = 33;
export const DRAG_DEFAULT_MS = 300;

const POINTER_KINDS = Object.freeze(['click', 'move', 'down', 'up', 'scroll', 'drag']);
const BUTTONS = Object.freeze(['left', 'right', 'middle']);
const KEY_SET = new Set(KEY_CODES);
const MOD_SET = new Set(MODIFIER_CODES);

// ---------------------------------------------------------------------------
// Coordinates & pointer action builders
// ---------------------------------------------------------------------------

export function clamp01(v) {
  return clamp01Round(v);
}

/** Clamp integer scroll delta into [-20, 20]. */
export function clampScroll(v) {
  const n = Math.trunc(Number(v) || 0);
  return Math.max(-SCROLL_LIMIT, Math.min(SCROLL_LIMIT, n));
}

export function makeMove(x, y) {
  return { kind: 'pointer.move', x: clamp01(x), y: clamp01(y) };
}

export function makeClick(x, y, { button = 'left', count = 1 } = {}) {
  const b = BUTTONS.includes(button) ? button : 'left';
  const c = count === 2 ? 2 : 1;
  return { kind: 'pointer.click', x: clamp01(x), y: clamp01(y), button: b, count: c };
}

export function makeDown(x, y, button = 'left') {
  return { kind: 'pointer.down', x: clamp01(x), y: clamp01(y), button: BUTTONS.includes(button) ? button : 'left' };
}

export function makeUp(x, y, button = 'left') {
  return { kind: 'pointer.up', x: clamp01(x), y: clamp01(y), button: BUTTONS.includes(button) ? button : 'left' };
}

/** Returns null when both deltas round to zero (relay rejects dx=dy=0). */
export function makeScroll(x, y, deltaX, deltaY) {
  const dx = clampScroll(deltaX);
  const dy = clampScroll(deltaY);
  if (dx === 0 && dy === 0) return null;
  return { kind: 'pointer.scroll', x: clamp01(x), y: clamp01(y), delta_x: dx, delta_y: dy };
}

export function makeDrag(fromX, fromY, toX, toY, durationMs = DRAG_DEFAULT_MS) {
  const d = Math.round(Number(durationMs) || DRAG_DEFAULT_MS);
  const dur = Math.max(DRAG_DURATION_MIN, Math.min(DRAG_DURATION_MAX, d));
  return { kind: 'pointer.drag', from_x: clamp01(fromX), from_y: clamp01(fromY), to_x: clamp01(toX), to_y: clamp01(toY), duration_ms: dur };
}

// ---------------------------------------------------------------------------
// Key actions
// ---------------------------------------------------------------------------

/**
 * Build a `key` action. Returns null for an unknown key code.
 * Modifiers are de-duplicated, filtered to the v1 set and capped at 4.
 */
export function makeKey(code, { action = 'press', modifiers = [] } = {}) {
  if (!KEY_SET.has(code)) return null;
  const act = action === 'down' || action === 'up' ? action : 'press';
  const mods = [];
  for (const m of Array.isArray(modifiers) ? modifiers : []) {
    if (MOD_SET.has(m) && !mods.includes(m)) mods.push(m);
    if (mods.length >= 4) break;
  }
  const a = { kind: 'key', code, action: act };
  if (mods.length) a.modifiers = mods;
  return a;
}

/** Sticky button ids ({ctrl,alt,shift,meta}) → wire modifier codes. */
export function modifierCodesFor(sticky = {}) {
  const out = [];
  for (const id of ['ctrl', 'alt', 'shift', 'meta']) {
    if (sticky && sticky[id]) out.push(STICKY_MODIFIER_CODES[id]);
  }
  return out;
}

/** Modifier codes implied by a keyboard/mouse event's modifier state. */
export function modifiersFromEvent(ev = {}) {
  const out = [];
  if (ev.ctrlKey) out.push('ControlLeft');
  if (ev.altKey) out.push('AltLeft');
  if (ev.shiftKey) out.push('ShiftLeft');
  if (ev.metaKey) out.push('MetaLeft');
  return out;
}

/** Union of event modifiers and sticky modifiers (dedup, stable order). */
export function mergeModifiers(evMods = [], sticky = {}) {
  const out = [];
  for (const m of [...(evMods || []), ...modifierCodesFor(sticky)]) {
    if (MOD_SET.has(m) && !out.includes(m)) out.push(m);
    if (out.length >= 4) break;
  }
  return out;
}

const KEY_EVENT_MAP = Object.freeze({
  Enter: 'Enter',
  Escape: 'Escape',
  Esc: 'Escape',
  Tab: 'Tab',
  Backspace: 'Backspace',
  Delete: 'Delete',
  Insert: 'Insert',
  Home: 'Home',
  End: 'End',
  PageUp: 'PageUp',
  PageDown: 'PageDown',
  ArrowUp: 'ArrowUp',
  ArrowDown: 'ArrowDown',
  ArrowLeft: 'ArrowLeft',
  ArrowRight: 'ArrowRight',
  ' ': 'Space',
  Spacebar: 'Space',
});

// When a host only exposes D-pad keys (TV), hardware arrows/Enter map onto them.
const DPAD_FALLBACK = Object.freeze({
  ArrowUp: 'DpadUp',
  ArrowDown: 'DpadDown',
  ArrowLeft: 'DpadLeft',
  ArrowRight: 'DpadRight',
  Enter: 'DpadCenter',
  Escape: 'Back',
  Backspace: 'Back',
});

function functionKeyCode(key) {
  const m = /^F([1-9]|1[0-2])$/.exec(key);
  return m ? `F${m[1]}` : null;
}

/**
 * Resolve a KeyboardEvent.key to a wire key code that the host supports.
 * Returns null when the key is not expressible in v1 or not declared by the host.
 */
export function resolveKeyCode(key, availableKeys) {
  const set = availableKeys instanceof Set ? availableKeys : new Set(Array.isArray(availableKeys) ? availableKeys : []);
  if (set.size === 0 || typeof key !== 'string') return null;
  const direct = KEY_EVENT_MAP[key] || functionKeyCode(key);
  if (direct && set.has(direct)) return direct;
  const alt = direct ? DPAD_FALLBACK[direct] : null;
  if (alt && set.has(alt)) return alt;
  return null;
}

// US-layout fallback: KeyboardEvent.key → physical-ish key code.
const PRINTABLE_KEY_CODES = Object.freeze({
  ' ': 'Space',
  '-': 'Minus', _: 'Minus', '=': 'Equal', '+': 'Equal',
  '[': 'BracketLeft', '{': 'BracketLeft', ']': 'BracketRight', '}': 'BracketRight',
  '\\': 'Backslash', '|': 'Backslash', ';': 'Semicolon', ':': 'Semicolon',
  "'": 'Quote', '"': 'Quote', '`': 'Backquote', '~': 'Backquote',
  ',': 'Comma', '<': 'Comma', '.': 'Period', '>': 'Period', '/': 'Slash', '?': 'Slash',
  '!': 'Digit1', '@': 'Digit2', '#': 'Digit3', '$': 'Digit4', '%': 'Digit5',
  '^': 'Digit6', '&': 'Digit7', '*': 'Digit8', '(': 'Digit9', ')': 'Digit0',
});

/** Map a printable KeyboardEvent.key to a wire key code (US layout). */
export function keyCodeFromKey(key) {
  if (typeof key !== 'string') return null;
  if (key.length === 1) {
    if (key >= 'a' && key <= 'z') return `Key${key.toUpperCase()}`;
    if (key >= 'A' && key <= 'Z') return `Key${key}`;
    if (key >= '0' && key <= '9') return `Digit${key}`;
    if (PRINTABLE_KEY_CODES[key]) return PRINTABLE_KEY_CODES[key];
    return null;
  }
  if (KEY_EVENT_MAP[key]) return KEY_EVENT_MAP[key];
  return functionKeyCode(key);
}

/**
 * Resolve a hardware keyboard event into a wire key action descriptor.
 * Preference order: ev.code when it is a protocol key code (desktop direct
 * control), then ev.key mapped to a code (named keys / US layout fallback).
 * The result is capability-gated against availableKeys; null means "do not
 * send a key action".
 *
 * @param {{code?: string, key?: string, type?: string, ctrlKey?: boolean, altKey?: boolean, shiftKey?: boolean, metaKey?: boolean}} ev
 * @param {string[]|Set<string>} availableKeys  plan.keys from host capabilities
 * @param {{sticky?: Object, action?: 'down'|'up'|'press', supportsDownUp?: boolean}} opts
 * @returns {{code: string, action: 'down'|'up'|'press', modifiers: string[]} | null}
 */
export function resolveKeyEvent(ev, availableKeys, {
  sticky = {},
  action,
  supportsDownUp = true,
} = {}) {
  if (!ev || typeof ev !== 'object') return null;
  const set = availableKeys instanceof Set ? availableKeys : new Set(Array.isArray(availableKeys) ? availableKeys : []);
  if (set.size === 0) return null;
  const codeRaw = typeof ev.code === 'string' && KEY_SET.has(ev.code) ? ev.code : null;
  const fromKey = codeRaw ? null : keyCodeFromKey(ev.key);
  let code = codeRaw || fromKey;
  if (!code) return null;
  if (!set.has(code)) {
    // Named keys can fall back to the host's D-pad equivalents (TV hosts).
    const alt = DPAD_FALLBACK[code];
    if (alt && set.has(alt)) code = alt;
    else return null;
  }
  const mods = mergeModifiers(modifiersFromEvent(ev), sticky);
  let act = action === 'down' || action === 'up' || action === 'press'
    ? action
    : (ev.type === 'keyup' ? 'up' : 'down');
  if (!supportsDownUp) {
    if (act === 'up') return null;
    act = 'press';
  }
  return { code, action: act, modifiers: mods };
}

/** Printable single-character key from a hardware keyboard event (text fallback). */
export function printableFromKey(key, ev = {}) {
  if (typeof key !== 'string' || key.length !== 1) return null;
  if (ev.ctrlKey || ev.metaKey || ev.altKey) return null;
  const cp = key.codePointAt(0);
  if (cp < 0x20 || (cp >= 0x7f && cp <= 0x9f)) return null;
  return key;
}

// ---------------------------------------------------------------------------
// Text actions
// ---------------------------------------------------------------------------

/** Remove characters the protocol forbids in `text` (C0 except \t \n, DEL, C1). */
export function sanitizeText(text) {
  let out = '';
  for (const ch of String(text ?? '')) {
    const cp = ch.codePointAt(0);
    if (cp === 0x09 || cp === 0x0a) out += ch;
    else if (cp < 0x20 || (cp >= 0x7f && cp <= 0x9f)) continue;
    else out += ch;
  }
  return out;
}

export function utf8Length(text) {
  return new TextEncoder().encode(String(text)).length;
}

/**
 * Split text into protocol-sized chunks: ≤ maxScalars Unicode scalars and
 * ≤ maxBytes UTF-8 bytes each. Boundaries never split a code point.
 */
export function chunkText(text, { maxScalars = TEXT_MAX_SCALARS, maxBytes = TEXT_MAX_BYTES } = {}) {
  const clean = sanitizeText(text);
  const chunks = [];
  let cur = '';
  let curScalars = 0;
  let curBytes = 0;
  for (const ch of clean) {
    const b = utf8Length(ch);
    if (curScalars > 0 && (curScalars + 1 > maxScalars || curBytes + b > maxBytes)) {
      chunks.push(cur);
      cur = '';
      curScalars = 0;
      curBytes = 0;
    }
    if (b > maxBytes) continue; // unreachable for valid UTF-8 (≤4 bytes) unless maxBytes < 4
    cur += ch;
    curScalars += 1;
    curBytes += b;
  }
  if (cur) chunks.push(cur);
  return chunks;
}

export function stripSentinel(value) {
  const s = String(value ?? '');
  return s.startsWith(TEXT_SENTINEL) ? s.slice(1) : s;
}

export function withSentinel(value) {
  return TEXT_SENTINEL + stripSentinel(value);
}

/**
 * Diff the previous and next text-bar values into protocol actions.
 * The controller owns a text field whose value is always SENTINEL + sent text
 * (the sentinel keeps the soft-keyboard caret at the end). Editing is modelled
 * as: delete the common-prefix tail with Backspace presses, then insert the
 * new tail as chunked `text` actions. This reproduces `next` exactly even for
 * mid-string edits, because the host caret always sits at the end.
 *
 * @param {string} prevValue
 * @param {string} nextValue
 * @param {{canBackspace?: boolean}} opts  when false (e.g. TV without Backspace),
 *   only pure appends are expressible; anything else is reported as unsupported
 *   and `value` stays at the previous text so the caller can revert the field.
 * @returns {{actions:Array, backspaces:number, inserted:string, unsupported:boolean, value:string}}
 */
export function textDiff(prevValue, nextValue, { canBackspace = true } = {}) {
  const prev = stripSentinel(prevValue);
  const next = stripSentinel(nextValue);
  if (prev === next) return { actions: [], backspaces: 0, inserted: '', unsupported: false, value: prev };
  const a = [...prev];
  const b = [...next];
  if (!canBackspace) {
    if (b.length >= a.length && a.every((ch, i) => ch === b[i])) {
      const inserted = b.slice(a.length).join('');
      const actions = chunkText(inserted).map((t) => ({ kind: 'text', text: t }));
      return { actions, backspaces: 0, inserted, unsupported: false, value: next };
    }
    return { actions: [], backspaces: Math.max(0, a.length - commonPrefix(a, b)), inserted: '', unsupported: true, value: prev };
  }
  const p = commonPrefix(a, b);
  const backspaces = a.length - p;
  const inserted = b.slice(p).join('');
  const actions = [];
  for (let i = 0; i < backspaces; i++) actions.push(makeKey('Backspace', { action: 'press' }));
  for (const t of chunkText(inserted)) actions.push({ kind: 'text', text: t });
  return { actions, backspaces, inserted, unsupported: false, value: next };
}

function commonPrefix(a, b) {
  const min = Math.min(a.length, b.length);
  let p = 0;
  while (p < min && a[p] === b[p]) p++;
  return p;
}

// ---------------------------------------------------------------------------
// Scroll accumulation (float wheel/touch deltas → integer notches)
// ---------------------------------------------------------------------------

/**
 * Accumulate fractional scroll input and emit integer notch deltas.
 * fromFinger(dxPx, dyPx): finger/content movement in CSS px — content follows
 *   the finger, so moving the finger up (dyPx < 0) yields delta_y > 0 (scroll
 *   down), matching the wheel convention delta_y > 0 = scroll down.
 * fromWheel(dx, dy, pxPerUnit): wheel deltas already in scroll direction.
 */
export function createScrollAccumulator({ notchPx = 28, maxEmit = SCROLL_LIMIT } = {}) {
  let fx = 0;
  let fy = 0;
  const clampAcc = (v) => Math.max(-maxEmit, Math.min(maxEmit, v));
  function emit() {
    let dx = Math.trunc(fx);
    let dy = Math.trunc(fy);
    if (dx === 0 && dy === 0) return { dx: 0, dy: 0 };
    dx = Math.max(-maxEmit, Math.min(maxEmit, dx));
    dy = Math.max(-maxEmit, Math.min(maxEmit, dy));
    fx = clampAcc(fx - dx);
    fy = clampAcc(fy - dy);
    return { dx, dy };
  }
  return {
    reset() {
      fx = 0;
      fy = 0;
    },
    fromFinger(dxPx, dyPx) {
      fx += -(Number(dxPx) || 0) / notchPx;
      fy += -(Number(dyPx) || 0) / notchPx;
      return emit();
    },
    fromWheel(deltaX, deltaY, pxPerUnit = 1) {
      fx += ((Number(deltaX) || 0) * pxPerUnit) / notchPx;
      fy += ((Number(deltaY) || 0) * pxPerUnit) / notchPx;
      return emit();
    },
  };
}

/** Convert WheelEvent deltaMode to pixels per unit. */
export function wheelUnitScale(deltaMode, viewportHeight = 800) {
  if (deltaMode === 1) return 16;
  if (deltaMode === 2) return Math.max(100, Number(viewportHeight) || 800);
  return 1;
}

// ---------------------------------------------------------------------------
// Input pacing (client-side token bucket below the relay's 60 msg/s)
// ---------------------------------------------------------------------------

export function createPacer({ rate = INPUT_RATE, windowMs = 1000 } = {}) {
  let stamps = [];
  return {
    allow(nowMs) {
      while (stamps.length && stamps[0] <= nowMs - windowMs) stamps.shift();
      if (stamps.length >= rate) return false;
      stamps.push(nowMs);
      return true;
    },
    get used() {
      return stamps.length;
    },
    reset() {
      stamps = [];
    },
  };
}

// ---------------------------------------------------------------------------
// Capability gating (PROTOCOL §5.3 / §6): never send undeclared input
// ---------------------------------------------------------------------------

/**
 * Interpret host `capabilities.input`. `none` / empty means that channel is
 * unavailable. When all channels are unavailable the controller is watch-only.
 */
export function resolveInputPlan(caps) {
  const input = caps && typeof caps === 'object' && caps.input && typeof caps.input === 'object' ? caps.input : {};
  const pointerRaw = Array.isArray(input.pointer) ? input.pointer : [];
  const pointer = [];
  for (const k of pointerRaw) if (POINTER_KINDS.includes(k) && !pointer.includes(k)) pointer.push(k);
  const keysRaw = Array.isArray(input.keys) ? input.keys : [];
  const keys = [];
  for (const k of keysRaw) if (KEY_SET.has(k) && !keys.includes(k)) keys.push(k);
  const keyInjection = typeof input.key_injection === 'string' ? input.key_injection : 'none';
  const textMode = typeof input.text === 'string' ? input.text : 'none';
  const canClick = pointer.includes('click');
  const canMove = pointer.includes('move');
  const canDownUp = pointer.includes('down') && pointer.includes('up');
  const canDrag = pointer.includes('drag');
  const canScroll = pointer.includes('scroll');
  const canPointer = canClick || canMove || canDownUp || canDrag || canScroll;
  const canKeys = keys.length > 0 && keyInjection !== 'none';
  const canText = textMode !== 'none';
  const canBackspace = canKeys && keys.includes('Backspace');
  const watchOnly = !canPointer && !canKeys && !canText;
  const missing = [];
  if (!canPointer) missing.push('pointer');
  if (!canKeys) missing.push('keys');
  if (!canText) missing.push('text');
  return {
    pointer,
    keys,
    keyInjection,
    textMode,
    canClick,
    canMove,
    canDownUp,
    canDrag,
    canScroll,
    canPointer,
    canKeys,
    canText,
    canBackspace,
    watchOnly,
    missing,
  };
}

/** Which on-screen input modes make sense for this host + capabilities. */
export function allowedModes(plan, hostPlatform) {
  const modes = [];
  if (plan.canClick || plan.canDownUp || plan.canDrag || plan.canScroll) modes.push('touch');
  if (plan.canMove && plan.canClick) modes.push('trackpad');
  const hasTvKey = plan.canKeys && plan.keys.some((k) => k === 'DpadUp' || k === 'DpadCenter' || k === 'Back' || k === 'Home');
  if (hasTvKey) modes.push('tv');
  void hostPlatform;
  return modes;
}

export function defaultModeFor(plan, hostPlatform) {
  const modes = allowedModes(plan, hostPlatform);
  if (modes.length === 0) return 'touch';
  if (hostPlatform === 'android_tv' && modes.includes('tv')) return 'tv';
  if (hostPlatform === 'windows' && modes.includes('trackpad')) return 'trackpad';
  if (modes.includes('touch')) return 'touch';
  return modes[0];
}

/** TV keys declared by the host, in canonical remote order. */
export function tvKeysFor(plan) {
  return plan.canKeys ? plan.keys.filter((k) => k === 'DpadUp' || k === 'DpadDown' || k === 'DpadLeft' || k === 'DpadRight' || k === 'DpadCenter' || k === 'Back' || k === 'Home' || k === 'Menu') : [];
}

// ---------------------------------------------------------------------------
// Validation (mirror of relay-side rules; refuse to send anything invalid)
// ---------------------------------------------------------------------------

function isNum01(v) {
  return typeof v === 'number' && Number.isFinite(v) && v >= 0 && v <= 1;
}

/** Returns null when valid, else a short reason string. */
export function validateAction(a) {
  if (!a || typeof a !== 'object' || Array.isArray(a)) return 'action must be an object';
  switch (a.kind) {
    case 'pointer.move':
      return isNum01(a.x) && isNum01(a.y) ? null : 'move x/y out of range';
    case 'pointer.click':
      if (!isNum01(a.x) || !isNum01(a.y)) return 'click x/y out of range';
      if (a.button !== undefined && !BUTTONS.includes(a.button)) return 'bad button';
      if (a.count !== undefined && a.count !== 1 && a.count !== 2) return 'bad count';
      return null;
    case 'pointer.down':
    case 'pointer.up':
      if (!isNum01(a.x) || !isNum01(a.y)) return 'x/y out of range';
      if (a.button !== undefined && !BUTTONS.includes(a.button)) return 'bad button';
      return null;
    case 'pointer.scroll': {
      if (!isNum01(a.x) || !isNum01(a.y)) return 'scroll x/y out of range';
      const dx = a.delta_x === undefined ? 0 : a.delta_x;
      const dy = a.delta_y === undefined ? 0 : a.delta_y;
      if (!Number.isInteger(dx) || !Number.isInteger(dy)) return 'delta must be int';
      if (dx < -SCROLL_LIMIT || dx > SCROLL_LIMIT || dy < -SCROLL_LIMIT || dy > SCROLL_LIMIT) return 'delta out of range';
      if (dx === 0 && dy === 0) return 'delta both zero';
      return null;
    }
    case 'pointer.drag':
      if (!isNum01(a.from_x) || !isNum01(a.from_y) || !isNum01(a.to_x) || !isNum01(a.to_y)) return 'drag coords out of range';
      if (a.duration_ms !== undefined && (!Number.isInteger(a.duration_ms) || a.duration_ms < DRAG_DURATION_MIN || a.duration_ms > DRAG_DURATION_MAX)) return 'duration_ms out of range';
      return null;
    case 'key': {
      if (typeof a.code !== 'string' || !KEY_SET.has(a.code)) return 'unknown key code';
      if (a.action !== undefined && !['press', 'down', 'up'].includes(a.action)) return 'bad key action';
      if (a.modifiers !== undefined) {
        if (!Array.isArray(a.modifiers)) return 'modifiers must be array';
        if (a.modifiers.length > 4) return 'too many modifiers';
        const seen = new Set();
        for (const m of a.modifiers) {
          if (!MOD_SET.has(m)) return 'bad modifier';
          if (seen.has(m)) return 'duplicate modifier';
          seen.add(m);
        }
      }
      return null;
    }
    case 'text': {
      if (typeof a.text !== 'string') return 'text must be string';
      const scalars = [...a.text];
      if (scalars.length < 1 || scalars.length > TEXT_MAX_SCALARS) return 'text length out of range';
      if (utf8Length(a.text) > TEXT_MAX_BYTES) return 'text utf8 too large';
      for (const ch of scalars) {
        const cp = ch.codePointAt(0);
        if (cp === 0x09 || cp === 0x0a) continue;
        if (cp < 0x20 || (cp >= 0x7f && cp <= 0x9f)) return 'control char not allowed';
      }
      return null;
    }
    default:
      return 'unknown kind';
  }
}
