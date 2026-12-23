//! In-memory sliding-window rate limiting (REST per IP / per device; WS per connection
//! buckets live in `ws.rs`). Single-process relay → in-memory is sufficient.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::util::Clock;

pub struct RateLimiter {
    clock: Clock,
    windows: Mutex<HashMap<String, VecDeque<u64>>>,
}

impl RateLimiter {
    pub fn new(clock: Clock) -> Self {
        RateLimiter {
            clock,
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Number of recorded hits for `key` still inside the trailing `window_ms`.
    fn count_locked(dq: &mut VecDeque<u64>, now: u64, window_ms: u64) -> usize {
        while let Some(front) = dq.front() {
            if now.saturating_sub(*front) >= window_ms {
                dq.pop_front();
            } else {
                break;
            }
        }
        dq.len()
    }

    /// True when `key` has fewer than `limit` hits in the trailing `window_ms`.
    /// Does not record anything (use [`RateLimiter::record`] after all checks pass).
    pub fn check(&self, key: &str, limit: u32, window_ms: u64) -> bool {
        let now = (self.clock)();
        let mut map = self.windows.lock().unwrap();
        Self::prune(&mut map, now);
        let dq = map.entry(key.to_string()).or_default();
        Self::count_locked(dq, now, window_ms) < limit as usize
    }

    /// Record one hit at the current (injected) time.
    pub fn record(&self, key: &str) {
        let now = (self.clock)();
        let mut map = self.windows.lock().unwrap();
        map.entry(key.to_string()).or_default().push_back(now);
    }

    /// Check-and-record in one step.
    pub fn allow(&self, key: &str, limit: u32, window_ms: u64) -> bool {
        let now = (self.clock)();
        let mut map = self.windows.lock().unwrap();
        Self::prune(&mut map, now);
        let dq = map.entry(key.to_string()).or_default();
        if Self::count_locked(dq, now, window_ms) >= limit as usize {
            return false;
        }
        dq.push_back(now);
        true
    }

    /// Drop keys whose newest hit is older than one hour (bounded memory).
    fn prune(map: &mut HashMap<String, VecDeque<u64>>, now: u64) {
        if map.len() < 4096 {
            return;
        }
        let horizon = 3_600_000u64;
        map.retain(|_, dq| dq.back().map(|t| now.saturating_sub(*t) < horizon).unwrap_or(false));
    }
}
