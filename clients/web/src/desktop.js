// Pure desktop-browser detection helpers (no DOM at import time; safe in Node).
//
// A "desktop direct-control" browser is a non-mobile browser with a fine
// pointer (mouse/trackpad) and no touch screen, or one where a real mouse
// pointerdown has been observed. Touch-first devices (phones, tablets, TVs)
// keep the existing touch / trackpad / TV modes.

const MOBILE_UA_RE = /Android|iPhone|iPad|iPod|Mobile|Windows Phone|Silk|Kindle/i;

export function isMobileUserAgent(userAgent) {
  return typeof userAgent === 'string' && MOBILE_UA_RE.test(userAgent);
}

/**
 * @param {{finePointer?: boolean, maxTouchPoints?: number, userAgent?: string, sawMousePointer?: boolean}} info
 * @returns {boolean} true for desktop direct-control mode
 */
export function detectDesktopMode(info = {}) {
  const finePointer = info.finePointer === true;
  const maxTouchPoints = Number.isFinite(info.maxTouchPoints) ? Math.max(0, info.maxTouchPoints) : 0;
  const sawMousePointer = info.sawMousePointer === true;
  if (isMobileUserAgent(info.userAgent || '')) return false;
  if (maxTouchPoints > 0) return false;
  return finePointer || sawMousePointer;
}

/** Read browser capabilities and feed the pure detector. */
export function detectDesktopModeFromWindow(win = globalThis) {
  try {
    const mm = typeof win.matchMedia === 'function' ? win.matchMedia('(pointer: fine)') : null;
    const nav = win.navigator || {};
    return detectDesktopMode({
      finePointer: !!(mm && mm.matches),
      maxTouchPoints: typeof nav.maxTouchPoints === 'number' ? nav.maxTouchPoints : 0,
      userAgent: typeof nav.userAgent === 'string' ? nav.userAgent : '',
    });
  } catch {
    return false;
  }
}
