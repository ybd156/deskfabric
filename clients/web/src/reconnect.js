// Reconnect backoff (controller side). Pure: randomness is injected for tests.
//
// Schedule: attempt 0 → 500 ms, 1 → 1000, 2 → 2000, 3 → 4000, 4 → 8000,
// 5+ → 10000 (cap). Each delay is jittered by ±20 % so many controllers do not
// stampede the relay after a restart. The attempt counter resets only after a
// successful hello.ok (not merely after the TCP/WS open).

export const BACKOFF_DEFAULTS = Object.freeze({ baseMs: 500, factor: 2, capMs: 10000, jitter: 0.2 });

/** Delay in ms before reconnect attempt number `attempt` (0-based). */
export function backoffDelay(attempt, rand = Math.random, opts = {}) {
  const { baseMs, factor, capMs, jitter } = { ...BACKOFF_DEFAULTS, ...opts };
  const n = Number.isFinite(attempt) ? Math.max(0, Math.floor(attempt)) : 0;
  const raw = Math.min(capMs, baseMs * Math.pow(factor, n));
  const r = typeof rand === 'function' ? rand() : 0.5;
  const clampedR = Number.isFinite(r) ? Math.min(1, Math.max(0, r)) : 0.5;
  const factorJ = 1 + jitter * (clampedR * 2 - 1); // rand=0 → 1-jitter, 0.5 → 1, 1 → 1+jitter
  return Math.round(Math.min(capMs * (1 + jitter), raw * factorJ));
}

/**
 * Stateful helper around backoffDelay: tracks the attempt count and whether a
 * reconnect is currently scheduled. The browser layer owns the setTimeout.
 */
export function createReconnect({ rand = Math.random, opts = {} } = {}) {
  let attempt = 0;
  let timer = null;
  let generation = 0;
  return {
    get attempt() {
      return attempt;
    },
    get scheduled() {
      return timer !== null;
    },
    /** Next delay for the current attempt and advance the counter. */
    next() {
      const delay = backoffDelay(attempt, rand, opts);
      attempt += 1;
      return delay;
    },
    /** Remember the timer handle so cancel() can clear it. */
    setTimer(handle) {
      timer = handle;
    },
    /** Reset the counter after a successful hello.ok. */
    reset() {
      attempt = 0;
      timer = null;
    },
    /** Cancel any pending timer; returns true if one was cleared. */
    cancel() {
      generation += 1;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
        return true;
      }
      return false;
    },
    /** Token used to ignore stale callbacks after cancel(). */
    get generation() {
      return generation;
    },
  };
}
