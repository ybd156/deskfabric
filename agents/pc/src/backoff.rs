//! Reconnect backoff: 0.5, 1, 2, 4, 8, 10 s (cap), ±20 % jitter (PROTOCOL.md §8).

use std::time::Duration;

pub const STEPS_MS: [u64; 6] = [500, 1000, 2000, 4000, 8000, 10000];

pub trait Rng {
    /// Uniform in [0, 1).
    fn next_unit(&mut self) -> f64;
}

pub struct SystemRng;

impl Rng for SystemRng {
    fn next_unit(&mut self) -> f64 {
        let mut b = [0u8; 8];
        let _ = getrandom::getrandom(&mut b);
        let v = u64::from_le_bytes(b);
        (v >> 11) as f64 / (1u64 << 53) as f64
    }
}

pub struct Backoff {
    idx: usize,
    last_ms: u64,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

impl Backoff {
    pub fn new() -> Self {
        Backoff { idx: 0, last_ms: 0 }
    }

    /// Back to the first step (called after a successful hello).
    pub fn reset(&mut self) {
        self.idx = 0;
        self.last_ms = 0;
    }

    pub fn last_ms(&self) -> u64 {
        self.last_ms
    }

    pub fn next_delay(&mut self) -> Duration {
        self.next_delay_with(&mut SystemRng)
    }

    pub fn next_delay_with(&mut self, rng: &mut dyn Rng) -> Duration {
        let base = STEPS_MS[self.idx.min(STEPS_MS.len() - 1)];
        if self.idx < STEPS_MS.len() - 1 {
            self.idx += 1;
        }
        let jitter = 0.8 + 0.4 * rng.next_unit(); // ±20 %
        let ms = ((base as f64) * jitter).round().max(1.0) as u64;
        self.last_ms = ms;
        Duration::from_millis(ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(f64);
    impl Rng for Fixed {
        fn next_unit(&mut self) -> f64 {
            self.0
        }
    }

    #[test]
    fn sequence_grows_and_caps() {
        let mut b = Backoff::new();
        let mut rng = Fixed(0.5);
        let got: Vec<u64> = (0..8)
            .map(|_| b.next_delay_with(&mut rng).as_millis() as u64)
            .collect();
        assert_eq!(got, vec![500, 1000, 2000, 4000, 8000, 10000, 10000, 10000]);
        b.reset();
        assert_eq!(b.next_delay_with(&mut rng).as_millis(), 500);
    }

    #[test]
    fn jitter_bounds() {
        let mut b = Backoff::new();
        let mut lo = Fixed(0.0);
        assert_eq!(b.next_delay_with(&mut lo).as_millis(), 400);
        let mut hi = Fixed(0.999_999);
        let ms = b.next_delay_with(&mut hi).as_millis();
        assert!((999..=1200).contains(&ms), "ms={ms}");
    }
}
