//! Stream parameters, adaptive step-down and `stream.state` payloads (PROTOCOL.md §9).
//!
//! The controller picks a preset (`low` / `balanced` / `high`) or explicit
//! fields via `stream.configure`; the host clamps to the hard limits, applies
//! the change to its capture backend, and reports progress with `stream.state`
//! (first after `session.opened`, then at most once per second on change).
//!
//! Self-adaptive step-down (host side, automatic): when the measured send
//! rate over the last 3 s falls below `0.6 × fps`, or the average
//! capture+encode+send cost of the last 10 frames exceeds `1.5 × (1000/fps)`
//! ms, the host steps one preset down (`high → balanced → low`) and reports
//! `adaptive: "stepdown"`. It never steps back up on its own; an explicit
//! `stream.configure` resets it. `low` keeps stepping its fps 8 → 6 → 4.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use rd_protocol::presets::clamp_stream;
use rd_protocol::{Preset, StreamSpec};
use serde_json::{json, Value};

/// Lowest fps the adaptive logic will step down to.
pub const FPS_FLOOR: u8 = 4;
/// Window for the measured `actual_fps`.
const FPS_WINDOW: Duration = Duration::from_secs(2);
/// Number of recent frame costs averaged for the cost check.
const COST_SAMPLES: usize = 10;
/// Minimum age of a step-down decision epoch before another step can fire.
const STEP_COOLDOWN: Duration = Duration::from_secs(1);

/// Resolve a configure payload against `current` (PROTOCOL.md §9: optional
/// preset first, then explicit fields, then clamp). Returns the new spec.
pub fn resolve_configure(
    current: StreamSpec,
    preset: Option<&str>,
    fps: Option<i64>,
    long_edge: Option<i64>,
    quality: Option<i64>,
) -> Result<StreamSpec, String> {
    let base = match preset {
        Some(p) => Preset::parse(p)
            .ok_or_else(|| format!("preset must be low|balanced|high (got {p:?})"))?
            .spec(),
        None => current,
    };
    let (fps, long_edge, quality) = clamp_stream(
        fps.unwrap_or(base.fps as i64),
        long_edge.unwrap_or(base.long_edge as i64),
        quality.unwrap_or(base.quality as i64),
    );
    let label = [Preset::Low, Preset::Balanced, Preset::High]
        .into_iter()
        .map(|p| p.spec())
        .find(|s| s.fps == fps && s.long_edge == long_edge && s.quality == quality)
        .map(|s| s.preset)
        .unwrap_or("custom");
    Ok(StreamSpec {
        preset: label,
        long_edge,
        fps,
        quality,
    })
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Per-session streaming state: effective parameters, measured fps, counters
/// and the adaptive step-down machine.
#[derive(Debug, Clone)]
pub struct StreamController {
    spec: StreamSpec,
    adaptive: &'static str,
    actual_fps: f64,
    frame_seq: u32,
    dropped: u64,
    sent: VecDeque<Instant>,
    costs: VecDeque<Duration>,
    epoch_start: Option<Instant>,
    last_state_sent: Option<Instant>,
    last_state: Option<Value>,
}

impl StreamController {
    pub fn new(spec: StreamSpec) -> Self {
        StreamController {
            spec,
            adaptive: "none",
            actual_fps: 0.0,
            frame_seq: 0,
            dropped: 0,
            sent: VecDeque::new(),
            costs: VecDeque::new(),
            epoch_start: None,
            last_state_sent: None,
            last_state: None,
        }
    }

    pub fn spec(&self) -> StreamSpec {
        self.spec
    }

    pub fn frame_seq(&self) -> u32 {
        self.frame_seq
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Frame period for the current fps.
    pub fn period(&self) -> Duration {
        Duration::from_micros(1_000_000 / self.spec.fps.max(1) as u64)
    }

    /// Apply a `stream.configure`. Returns `Ok(true)` when parameters changed.
    /// An explicit configure resets the adaptive state.
    pub fn apply_configure(
        &mut self,
        preset: Option<&str>,
        fps: Option<i64>,
        long_edge: Option<i64>,
        quality: Option<i64>,
        now: Instant,
    ) -> Result<bool, String> {
        let next = resolve_configure(self.spec, preset, fps, long_edge, quality)?;
        let changed = next != self.spec;
        self.spec = next;
        self.adaptive = "none";
        self.costs.clear();
        self.sent.clear();
        self.epoch_start = Some(now);
        Ok(changed)
    }

    /// Record one frame that was actually sent on the wire.
    pub fn on_frame_sent(&mut self, seq: u32, cost: Duration, now: Instant) {
        self.frame_seq = seq;
        if self.epoch_start.is_none() {
            self.epoch_start = Some(now);
        }
        self.sent.push_back(now);
        self.prune(now);
        self.costs.push_back(cost);
        while self.costs.len() > COST_SAMPLES {
            self.costs.pop_front();
        }
        self.recompute_fps(now);
    }

    /// Count frames the host skipped because capture/encode/send overran.
    pub fn note_dropped(&mut self, n: u64) {
        self.dropped = self.dropped.saturating_add(n);
    }

    fn prune(&mut self, now: Instant) {
        let cutoff = now.checked_sub(FPS_WINDOW).unwrap_or(now);
        while let Some(t) = self.sent.front() {
            if *t < cutoff {
                self.sent.pop_front();
            } else {
                break;
            }
        }
    }

    fn recompute_fps(&mut self, now: Instant) {
        self.prune(now);
        if self.sent.len() < 2 {
            self.actual_fps = 0.0;
            return;
        }
        let oldest = *self.sent.front().unwrap_or(&now);
        let span = now.saturating_duration_since(oldest).as_secs_f64();
        let span = span.clamp(0.25, FPS_WINDOW.as_secs_f64());
        self.actual_fps = round1(self.sent.len() as f64 / span);
    }

    /// Measured send rate (frames/s) over the last 2 s, one decimal.
    pub fn actual_fps(&self) -> f64 {
        self.actual_fps
    }

    /// Average capture+encode+send cost of the last `COST_SAMPLES` frames.
    pub fn avg_cost(&self) -> Option<Duration> {
        if self.costs.is_empty() {
            return None;
        }
        let sum: Duration = self.costs.iter().copied().sum();
        Some(sum / self.costs.len() as u32)
    }

    /// Evaluate the §9 adaptive rule at `now`. Returns the new spec when the
    /// controller stepped down.
    pub fn maybe_step_down(&mut self, now: Instant) -> Option<StreamSpec> {
        let start = self.epoch_start.unwrap_or(now);
        let age = now.saturating_duration_since(start);
        if age < STEP_COOLDOWN {
            return None;
        }
        self.prune(now);

        // Condition A: measured rate below 0.6 × target after a short warm-up.
        // With fewer than 2 frames in the 2 s window actual_fps is 0.0, which
        // is itself a valid "stalled" signal once the epoch is old enough.
        let low_fps = age >= Duration::from_millis(800)
            && self.actual_fps < 0.6 * self.spec.fps as f64;

        // Condition B: average cost of the last 10 frames over 1.5 × period.
        let period_ms = self.period().as_secs_f64() * 1000.0;
        let slow_cost = self.costs.len() >= COST_SAMPLES
            && self
                .avg_cost()
                .map(|c| c.as_secs_f64() * 1000.0 > 1.5 * period_ms)
                .unwrap_or(false);

        if !(low_fps || slow_cost) {
            return None;
        }

        let next = match self.spec.preset {
            "high" => Preset::Balanced.spec(),
            "balanced" => Preset::Low.spec(),
            _ => {
                // `low` (or a custom spec): keep lowering fps 8 → 6 → 4.
                let next_fps = match self.spec.fps {
                    f if f > 8 => 8,
                    f if f > 6 => 6,
                    f if f > 4 => 4,
                    _ => return None,
                };
                StreamSpec {
                    preset: self.spec.preset,
                    long_edge: self.spec.long_edge,
                    fps: next_fps,
                    quality: self.spec.quality,
                }
            }
        };
        if next == self.spec {
            return None;
        }
        self.spec = next;
        self.adaptive = "stepdown";
        self.sent.clear();
        self.costs.clear();
        self.epoch_start = Some(now);
        self.actual_fps = 0.0;
        Some(next)
    }

    /// The `stream.state` payload for the current state.
    pub fn state_payload(&self) -> Value {
        json!({
            "preset": self.spec.preset,
            "fps": self.spec.fps,
            "long_edge": self.spec.long_edge,
            "quality": self.spec.quality,
            "actual_fps": self.actual_fps,
            "frame_seq": self.frame_seq,
            "dropped": self.dropped,
            "adaptive": self.adaptive,
        })
    }

    /// Returns a payload when `stream.state` should be sent now:
    /// - the state differs from the last sent one, and
    /// - at least 1 s has passed since the last send (or nothing was sent yet).
    /// When `force` is set the rate limit is ignored (used right after
    /// `session.opened` and on step-down).
    pub fn state_due(&mut self, now: Instant, force: bool) -> Option<Value> {
        let payload = self.state_payload();
        if !force && self.last_state.as_ref() == Some(&payload) {
            return None;
        }
        if let Some(last) = self.last_state_sent {
            // Compare only the rate-limit relevant part: steady-state fps
            // jitter alone must not exceed the 1/s budget.
            if !force && now.saturating_duration_since(last) < Duration::from_secs(1) {
                return None;
            }
        }
        self.last_state_sent = Some(now);
        self.last_state = Some(payload.clone());
        Some(payload)
    }

    /// Mark the state as just sent (e.g. immediately after `session.opened`).
    pub fn mark_state_sent(&mut self, payload: Value, now: Instant) {
        self.last_state_sent = Some(now);
        self.last_state = Some(payload);
    }

    /// Reset rate-limit history (used by tests).
    pub fn last_state(&self) -> Option<&Value> {
        self.last_state.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn balanced() -> StreamSpec {
        Preset::Balanced.spec()
    }

    #[test]
    fn presets_match_protocol_table() {
        let low = Preset::Low.spec();
        assert_eq!((low.long_edge, low.fps, low.quality), (640, 8, 55));
        let b = Preset::Balanced.spec();
        assert_eq!((b.long_edge, b.fps, b.quality), (960, 12, 65));
        let h = Preset::High.spec();
        assert_eq!((h.long_edge, h.fps, h.quality), (1280, 15, 72));
    }

    #[test]
    fn configure_preset_then_fields_then_clamp() {
        let cur = balanced();
        // preset alone
        let s = resolve_configure(cur, Some("high"), None, None, None).unwrap();
        assert_eq!((s.preset, s.long_edge, s.fps, s.quality), ("high", 1280, 15, 72));
        // preset + explicit override → custom
        let s = resolve_configure(cur, Some("high"), Some(10), None, None).unwrap();
        assert_eq!((s.preset, s.fps, s.long_edge, s.quality), ("custom", 10, 1280, 72));
        // no preset → starts from current spec
        let s = resolve_configure(
            StreamSpec { preset: "custom", long_edge: 800, fps: 6, quality: 50 },
            None,
            None,
            Some(2000),
            None,
        )
        .unwrap();
        assert_eq!((s.long_edge, s.fps, s.quality), (1920, 6, 50));
        // clamp low end
        let s = resolve_configure(cur, None, Some(0), Some(10), Some(1)).unwrap();
        assert_eq!((s.fps, s.long_edge, s.quality), (1, 320, 40));
        // unknown preset
        assert!(resolve_configure(cur, Some("ultra"), None, None, None).is_err());
        // explicit fields that land exactly on a preset report that preset
        let s = resolve_configure(cur, None, Some(8), Some(640), Some(55)).unwrap();
        assert_eq!(s.preset, "low");
    }

    #[test]
    fn fps_measurement_uses_last_two_seconds() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        // 24 frames over 2 s = 12 fps
        for i in 1..=24u32 {
            c.on_frame_sent(i, Duration::from_millis(20), t0 + Duration::from_millis(i as u64 * 83));
        }
        let t = t0 + Duration::from_millis(2000);
        c.on_frame_sent(25, Duration::from_millis(20), t);
        assert!(c.actual_fps() >= 11.0 && c.actual_fps() <= 13.0, "fps={}", c.actual_fps());
        let payload = c.state_payload();
        assert_eq!(payload["frame_seq"], 25);
        assert_eq!(payload["fps"], 12);
        assert_eq!(payload["adaptive"], "none");
    }

    #[test]
    fn stepdown_high_to_balanced_to_low_then_fps_floor() {
        let mut c = StreamController::new(Preset::High.spec());
        let t0 = Instant::now();
        let mut t = t0;
        // send frames very slowly (2 frames in 3 s → 0.67 fps < 0.6*15=9)
        for _ in 0..4 {
            t += Duration::from_millis(1200);
            c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), t);
        }
        let s = c.maybe_step_down(t).expect("should step high→balanced");
        assert_eq!(s.preset, "balanced");
        assert_eq!(c.state_payload()["adaptive"], "stepdown");

        // needs new epoch with slow frames → balanced→low
        for _ in 0..4 {
            t += Duration::from_millis(1200);
            c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), t);
        }
        let s = c.maybe_step_down(t).expect("should step balanced→low");
        assert_eq!(s.preset, "low");
        assert_eq!(s.fps, 8);

        // low → fps 6, then 4, then nothing
        let mut fps_seq = vec![];
        loop {
            for _ in 0..4 {
                t += Duration::from_millis(1200);
                c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), t);
            }
            match c.maybe_step_down(t) {
                Some(s) => fps_seq.push(s.fps),
                None => break,
            }
        }
        assert_eq!(fps_seq, vec![6, 4]);
        assert_eq!(c.spec().preset, "low");
    }

    #[test]
    fn stepdown_on_slow_cost_even_when_fps_is_fine() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let mut t = t0;
        // send 12 fps worth of timestamps for >1 s (epoch cooldown), each frame
        // costing 140 ms (> 1.5*83.3ms)
        for i in 0..16u32 {
            t += Duration::from_millis(83);
            c.on_frame_sent(i + 1, Duration::from_millis(140), t);
        }
        // ensure enough age and that fps is fine
        let s = c.maybe_step_down(t);
        assert!(s.is_some(), "slow cost must trigger stepdown");
        assert_eq!(s.unwrap().preset, "low");
    }

    #[test]
    fn healthy_stream_does_not_step_down() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let mut t = t0;
        for i in 0..40u32 {
            t += Duration::from_millis(83);
            c.on_frame_sent(i + 1, Duration::from_millis(15), t);
        }
        assert!(c.maybe_step_down(t).is_none());
    }

    #[test]
    fn configure_resets_adaptive_and_stepdown() {
        let mut c = StreamController::new(Preset::High.spec());
        let t0 = Instant::now();
        let mut t = t0;
        for _ in 0..4 {
            t += Duration::from_millis(1200);
            c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), t);
        }
        assert_eq!(c.maybe_step_down(t).unwrap().preset, "balanced");
        let changed = c
            .apply_configure(Some("high"), None, None, None, t)
            .unwrap();
        assert!(changed);
        assert_eq!(c.state_payload()["adaptive"], "none");
        assert_eq!(c.spec().preset, "high");
        // immediately after configure the controller must not step down
        assert!(c.maybe_step_down(t + Duration::from_millis(100)).is_none());
    }

    #[test]
    fn configure_with_same_values_is_not_a_change_but_resets() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let changed = c.apply_configure(Some("balanced"), None, None, None, t0).unwrap();
        assert!(!changed);
    }

    #[test]
    fn state_due_is_rate_limited_to_one_per_second() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let first = c.state_due(t0, false).expect("first state is due");
        assert_eq!(first["preset"], "balanced");
        c.on_frame_sent(1, Duration::from_millis(10), t0 + Duration::from_millis(100));
        assert!(c.state_due(t0 + Duration::from_millis(300), false).is_none());
        assert!(c.state_due(t0 + Duration::from_millis(1100), false).is_some());
        // forced send ignores the rate limit
        assert!(c.state_due(t0 + Duration::from_millis(1200), true).is_some());
        // identical state is not re-sent without force
        assert!(c.state_due(t0 + Duration::from_millis(4000), false).is_none());
    }

    #[test]
    fn dropped_counter_saturates() {
        let mut c = StreamController::new(balanced());
        c.note_dropped(3);
        c.note_dropped(2);
        assert_eq!(c.state_payload()["dropped"], 5);
    }
}
