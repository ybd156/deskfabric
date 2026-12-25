//! Stream parameters, adaptive step-down, bitrate budget and `stream.state`
//! payloads (PROTOCOL.md §9, protocol v1.5).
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
//! `stream.configure` resets it. `low` (or a custom spec) keeps lowering fps:
//! halving above 16, then the historical 8 → 6 → 4 ladder.
//!
//! Bitrate control (host side, protocol v1.5, v1.8 pacing): when
//! `max_bitrate_kbps > 0` every frame gets a byte budget of
//! `kbps * 1000 / 8 / fps` with a 1.5× burst allowance. A JPEG above the soft
//! limit is re-encoded once at a proportionally lower quality (floor 40).
//! If it is still above the soft limit the frame is **still sent** (never
//! dropped for the budget) and the next frame interval is stretched to
//! `frame_bytes * 8 / (kbps * 1000)` so the average bitrate stays within the
//! cap. Only protocol limits (`MAX_FRAME_BYTES`) or encode failures drop a
//! frame. `actual_kbps` is the wire rate measured over the last 2 s of sent
//! bytes.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use rd_protocol::presets::apply_stream_configure;
use rd_protocol::{Preset, StreamSpec};
use serde_json::{json, Value};

/// Lowest fps the adaptive logic will step down to.
pub const FPS_FLOOR: u8 = 4;
/// Window for the measured `actual_fps`.
const FPS_WINDOW: Duration = Duration::from_secs(3);
/// Window for the measured `actual_kbps`.
const BYTE_WINDOW: Duration = Duration::from_secs(2);
/// Number of recent frame costs averaged for the cost check.
const COST_SAMPLES: usize = 10;
/// Minimum age of a step-down decision epoch before another step can fire.
const STEP_COOLDOWN: Duration = Duration::from_secs(1);
/// Instantaneous per-frame allowance above the byte budget (1.5×).
const BUDGET_BURST_NUM: usize = 3;
const BUDGET_BURST_DEN: usize = 2;
/// Lowest quality a budget re-encode may step down to.
pub const BUDGET_MIN_QUALITY: u8 = 40;

/// Resolve a `stream.configure` payload (PROTOCOL.md §9: optional preset first,
/// then explicit fields, then clamp). Mirrors the relay's
/// `parse_stream_configure`: a payload without `preset` starts from the
/// protocol default base, not from the current spec.
pub fn resolve_configure(
    _current: StreamSpec,
    preset: Option<&str>,
    fps: Option<i64>,
    long_edge: Option<i64>,
    quality: Option<i64>,
    max_bitrate_kbps: Option<i64>,
) -> Result<StreamSpec, String> {
    let base = match preset {
        Some(p) => Some(
            Preset::parse(p)
                .ok_or_else(|| format!("preset must be low|balanced|high (got {p:?})"))?,
        ),
        None => None,
    };
    Ok(apply_stream_configure(
        base,
        fps,
        long_edge,
        quality,
        max_bitrate_kbps,
    ))
}

/// Per-frame byte budget for `max_bitrate_kbps` at `fps`. `None` when the
/// bitrate is unlimited (`0`).
pub fn frame_budget_bytes(max_bitrate_kbps: u32, fps: u8) -> Option<usize> {
    if max_bitrate_kbps == 0 {
        return None;
    }
    let fps = fps.max(1) as u64;
    let bytes = (max_bitrate_kbps as u64 * 1000 / 8) / fps;
    Some(bytes.max(1) as usize)
}

/// Soft per-frame limit: 1.5 × the per-frame budget (burst allowance).
pub fn frame_budget_soft(max_bitrate_kbps: u32, fps: u8) -> Option<usize> {
    frame_budget_bytes(max_bitrate_kbps, fps)
        .map(|b| (b * BUDGET_BURST_NUM / BUDGET_BURST_DEN).max(1))
}

/// What the host should do with an encoded frame of `jpeg_len` bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetVerdict {
    /// Within the soft limit (or no bitrate cap).
    Accept,
    /// Too big: re-encode once at `quality` (lower, never below 40).
    Reencode { quality: u8 },
    /// Still over the soft limit at the lowest allowed quality: send the frame
    /// anyway and pace the next one (`frame_pace_interval`) so the average
    /// bitrate stays within the cap. Dropping here would mean 0 fps on a busy
    /// screen (the v1.5 bug behind "会话已建立但一直没有画面").
    AcceptPaced,
}

/// Judge an encoded frame against the bitrate budget. Never drops for the
/// budget: at worst the frame is sent and paced.
pub fn judge_frame_size(
    max_bitrate_kbps: u32,
    fps: u8,
    quality: u8,
    jpeg_len: usize,
) -> BudgetVerdict {
    let Some(soft) = frame_budget_soft(max_bitrate_kbps, fps) else {
        return BudgetVerdict::Accept;
    };
    if jpeg_len <= soft {
        return BudgetVerdict::Accept;
    }
    // Re-encoding costs a second JPEG pass (≈15–25 ms at 960×600) on every
    // frame, which can halve the achievable fps. Only pay that when the frame
    // is more than 2× the soft budget (e.g. >75 KB @ 12 Mbps/60 fps); moderate
    // overshoot is absorbed by pacing the next capture instead.
    if jpeg_len <= soft.saturating_mul(2) {
        return BudgetVerdict::AcceptPaced;
    }
    // Lower quality in proportion to the overshoot, floored at 40 and at
    // least one step below the current quality.
    let scaled = (quality as f64 * soft as f64 / jpeg_len as f64).floor();
    let next = (scaled.max(BUDGET_MIN_QUALITY as f64) as u8).min(quality.saturating_sub(1));
    if next < BUDGET_MIN_QUALITY || next >= quality {
        return BudgetVerdict::AcceptPaced;
    }
    BudgetVerdict::Reencode { quality: next }
}

/// Minimum spacing between frames so that `frame_bytes` keeps the average
/// bitrate within `max_bitrate_kbps`: `frame_bytes * 8 / (kbps * 1000)` s.
/// `None` when the bitrate is unlimited (`0`) or the frame is empty.
pub fn frame_pace_interval(max_bitrate_kbps: u32, frame_bytes: usize) -> Option<Duration> {
    if max_bitrate_kbps == 0 || frame_bytes == 0 {
        return None;
    }
    let nanos = (frame_bytes as u128 * 8 * 1_000_000_000) / (max_bitrate_kbps as u128 * 1000);
    Some(Duration::from_nanos(nanos.min(u64::MAX as u128) as u64))
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Per-session streaming state: effective parameters, measured fps / kbps,
/// counters and the adaptive step-down machine.
#[derive(Debug, Clone)]
pub struct StreamController {
    spec: StreamSpec,
    adaptive: &'static str,
    actual_fps: f64,
    actual_kbps: u32,
    frame_seq: u32,
    dropped: u64,
    sent: VecDeque<Instant>,
    sent_bytes: VecDeque<(Instant, usize)>,
    costs: VecDeque<Duration>,
    epoch_start: Option<Instant>,
    last_state_sent: Option<Instant>,
    last_state: Option<Value>,
    /// False while the capture backend cannot deliver frames (locked desktop,
    /// display asleep). Streaming survives the outage and resumes automatically.
    screen_available: bool,
}

impl StreamController {
    pub fn new(spec: StreamSpec) -> Self {
        StreamController {
            spec,
            adaptive: "none",
            actual_fps: 0.0,
            actual_kbps: 0,
            frame_seq: 0,
            dropped: 0,
            sent: VecDeque::new(),
            sent_bytes: VecDeque::new(),
            costs: VecDeque::new(),
            epoch_start: None,
            last_state_sent: None,
            last_state: None,
            screen_available: true,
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

    /// Whether the host currently delivers frames. `false` means the screen
    /// cannot be captured right now (for example the desktop is locked or the
    /// display is asleep); controllers show a notice instead of closing.
    pub fn screen_available(&self) -> bool {
        self.screen_available
    }

    /// Record capture availability. Returns `true` when the value changed.
    pub fn set_screen_available(&mut self, available: bool) -> bool {
        if self.screen_available == available {
            return false;
        }
        self.screen_available = available;
        true
    }

    /// Frame period for the current fps.
    pub fn period(&self) -> Duration {
        Duration::from_micros(1_000_000 / self.spec.fps.max(1) as u64)
    }

    /// Per-frame byte budget right now (`None` = unlimited).
    pub fn frame_budget(&self) -> Option<usize> {
        frame_budget_bytes(self.spec.max_bitrate_kbps, self.spec.fps)
    }

    /// Soft per-frame limit right now (1.5 × budget, `None` = unlimited).
    pub fn frame_budget_soft(&self) -> Option<usize> {
        frame_budget_soft(self.spec.max_bitrate_kbps, self.spec.fps)
    }

    /// Extra spacing needed after a `frame_bytes` frame so the average
    /// bitrate stays within the cap (`None` = unlimited bitrate).
    pub fn pace_interval(&self, frame_bytes: usize) -> Option<Duration> {
        frame_pace_interval(self.spec.max_bitrate_kbps, frame_bytes)
    }

    /// Apply a `stream.configure`. Returns `Ok(true)` when parameters changed.
    /// An explicit configure resets the adaptive state.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_configure(
        &mut self,
        preset: Option<&str>,
        fps: Option<i64>,
        long_edge: Option<i64>,
        quality: Option<i64>,
        max_bitrate_kbps: Option<i64>,
        now: Instant,
    ) -> Result<bool, String> {
        let next = resolve_configure(
            self.spec,
            preset,
            fps,
            long_edge,
            quality,
            max_bitrate_kbps,
        )?;
        let changed = next != self.spec;
        self.spec = next;
        self.adaptive = "none";
        self.costs.clear();
        self.sent.clear();
        self.sent_bytes.clear();
        self.actual_kbps = 0;
        self.epoch_start = Some(now);
        Ok(changed)
    }

    /// Record one frame that was actually sent on the wire.
    pub fn on_frame_sent(&mut self, seq: u32, cost: Duration, bytes: usize, now: Instant) {
        self.frame_seq = seq;
        if self.epoch_start.is_none() {
            self.epoch_start = Some(now);
        }
        self.sent.push_back(now);
        self.sent_bytes.push_back((now, bytes));
        self.prune(now);
        self.costs.push_back(cost);
        while self.costs.len() > COST_SAMPLES {
            self.costs.pop_front();
        }
        self.recompute_fps(now);
        self.recompute_kbps(now);
    }

    /// Record a keep-alive frame: the last encoded frame re-sent while the
    /// screen is static. It counts as wire traffic for `actual_kbps`, but is
    /// excluded from the fps/cost statistics that drive the adaptive
    /// step-down (and it restarts the step-down warm-up window).
    pub fn on_keepalive_sent(&mut self, seq: u32, bytes: usize, now: Instant) {
        self.frame_seq = seq;
        self.sent_bytes.push_back((now, bytes));
        self.sent.clear();
        self.epoch_start = Some(now);
        self.actual_fps = 0.0;
        self.prune(now);
        self.recompute_kbps(now);
    }

    /// A tick that produced no frame for a non-congestion reason (static
    /// screen / `FrameSource::Unchanged`): excluded from drop accounting and
    /// from the adaptive fps evidence. The measurement window restarts so a
    /// long idle stretch never looks like a stalled stream.
    pub fn note_idle(&mut self, now: Instant) {
        self.sent.clear();
        self.actual_fps = 0.0;
        self.epoch_start = Some(now);
        self.prune(now);
        // Let actual_kbps decay while nothing is being sent.
        self.recompute_kbps(now);
    }

    /// Record a frame the host dropped on purpose (bitrate budget or frame
    /// size limit). It counts in `dropped`, and — like an idle tick — it is
    /// excluded from the adaptive fps evidence: an explicit bitrate cap must
    /// not trigger a step-down.
    pub fn note_budget_drop(&mut self, now: Instant) {
        self.dropped = self.dropped.saturating_add(1);
        self.sent.clear();
        self.actual_fps = 0.0;
        self.epoch_start = Some(now);
        self.prune(now);
        self.recompute_kbps(now);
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
        let byte_cutoff = now.checked_sub(BYTE_WINDOW).unwrap_or(now);
        while let Some((t, _)) = self.sent_bytes.front() {
            if *t < byte_cutoff {
                self.sent_bytes.pop_front();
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

    fn recompute_kbps(&mut self, now: Instant) {
        self.prune(now);
        if self.sent_bytes.is_empty() {
            self.actual_kbps = 0;
            return;
        }
        let total: u64 = self.sent_bytes.iter().map(|(_, b)| *b as u64).sum();
        let oldest = self.sent_bytes.front().map(|(t, _)| *t).unwrap_or(now);
        let span = now.saturating_duration_since(oldest).as_secs_f64();
        let span = span.clamp(0.25, BYTE_WINDOW.as_secs_f64());
        self.actual_kbps = ((total as f64 * 8.0 / 1000.0) / span).round() as u32;
    }

    /// Measured send rate (frames/s) over the last 3 s, one decimal.
    pub fn actual_fps(&self) -> f64 {
        self.actual_fps
    }

    /// Measured wire rate (kbps) over the last 2 s of sent bytes.
    pub fn actual_kbps(&self) -> u32 {
        self.actual_kbps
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
        // An empty `sent` window means the screen is static (`note_idle`) or
        // no frame has been produced yet — that is NOT a slow encoder and must
        // never step the stream down. (Before this guard, a static screen or
        // the first sparse frames after it drove the preset all the way to
        // 4–8 fps, the "帧率低/延时高" regression users saw on an idle desktop.)
        let low_fps = age >= Duration::from_millis(800)
            && self.sent.len() >= 2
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
            // Stepping `balanced` to `low` would cut the bitrate budget from
            // 12 Mbps to 4 Mbps, which on a moving desktop (software JPEG
            // ~35–60 KB/frame) yields *fewer* frames than staying at 960x600.
            // Instead keep the 12 Mbps budget and reduce the pixel load:
            // 960x600 q60 → 720x450 q50. This raises fps (fewer pixels to
            // scale/encode) without starving the frame rate on 4 Mbps.
            // `low` remains available only when the user explicitly selects it.
            "balanced" => StreamSpec {
                preset: "custom",
                long_edge: 720,
                quality: 50,
                ..Preset::Balanced.spec()
            },
            _ => {
                // `low` (or a custom spec): halve above 16, then keep the
                // historical 8 → 6 → 4 ladder.
                let next_fps = match self.spec.fps {
                    f if f > 16 => f / 2,
                    f if f > 8 => 8,
                    f if f > 6 => 6,
                    f if f > 4 => 4,
                    _ => return None,
                };
                StreamSpec {
                    fps: next_fps,
                    ..self.spec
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
            "max_bitrate_kbps": self.spec.max_bitrate_kbps,
            "actual_fps": self.actual_fps,
            "actual_kbps": self.actual_kbps,
            "frame_seq": self.frame_seq,
            "dropped": self.dropped,
            "adaptive": self.adaptive,
            "screen_available": self.screen_available,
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
        assert_eq!(
            (low.long_edge, low.fps, low.quality, low.max_bitrate_kbps),
            (640, 30, 50, 4000)
        );
        let b = Preset::Balanced.spec();
        assert_eq!(
            (b.long_edge, b.fps, b.quality, b.max_bitrate_kbps),
            (960, 60, 60, 12000)
        );
        let h = Preset::High.spec();
        assert_eq!(
            (h.long_edge, h.fps, h.quality, h.max_bitrate_kbps),
            (1280, 60, 70, 25000)
        );
    }

    #[test]
    fn configure_preset_then_fields_then_clamp() {
        let cur = balanced();
        // preset alone
        let s = resolve_configure(cur, Some("high"), None, None, None, None).unwrap();
        assert_eq!(
            (s.preset, s.long_edge, s.fps, s.quality, s.max_bitrate_kbps),
            ("high", 1280, 60, 70, 25000)
        );
        // preset + explicit overrides → custom
        let s = resolve_configure(cur, Some("high"), Some(144), None, None, Some(50_000)).unwrap();
        assert_eq!(
            (s.preset, s.fps, s.long_edge, s.quality, s.max_bitrate_kbps),
            ("custom", 144, 1280, 70, 50_000)
        );
        // fps above the protocol hard cap is clamped to 240
        let s = resolve_configure(cur, Some("high"), Some(1000), None, None, None).unwrap();
        assert_eq!(s.fps, 240);
        // no preset → protocol base (balanced), then explicit fields
        let s = resolve_configure(
            StreamSpec {
                preset: "custom",
                long_edge: 800,
                fps: 6,
                quality: 50,
                max_bitrate_kbps: 0,
            },
            None,
            None,
            Some(2000),
            None,
            None,
        )
        .unwrap();
        assert_eq!((s.long_edge, s.fps, s.quality, s.max_bitrate_kbps), (1920, 60, 60, 12000));
        // clamp low end
        let s = resolve_configure(cur, None, Some(0), Some(10), Some(1), Some(-5)).unwrap();
        assert_eq!((s.fps, s.long_edge, s.quality, s.max_bitrate_kbps), (1, 320, 40, 0));
        // clamp bitrate high end
        let s = resolve_configure(cur, None, None, None, None, Some(1_000_000)).unwrap();
        assert_eq!(s.max_bitrate_kbps, 200_000);
        // unknown preset
        assert!(resolve_configure(cur, Some("ultra"), None, None, None, None).is_err());
        // explicit fields that land exactly on a preset report that preset
        let s = resolve_configure(cur, Some("low"), Some(30), Some(640), Some(50), Some(4000)).unwrap();
        assert_eq!(s.preset, "low");
        // without a preset the protocol always reports "custom"
        let s = resolve_configure(cur, None, Some(30), Some(640), Some(50), Some(4000)).unwrap();
        assert_eq!(s.preset, "custom");
    }

    #[test]
    fn fps_measurement_uses_last_three_seconds() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        // 30 frames at 100 ms spacing (10 fps), oldest still inside the 3 s window
        for i in 1..=30u32 {
            c.on_frame_sent(i, Duration::from_millis(20), 10_000, t0 + Duration::from_millis(i as u64 * 100));
        }
        let t = t0 + Duration::from_millis(3000);
        assert!(c.actual_fps() >= 9.5 && c.actual_fps() <= 11.0, "fps={}", c.actual_fps());
        let payload = c.state_payload();
        assert_eq!(payload["frame_seq"], 30);
        assert_eq!(payload["fps"], 60);
        assert_eq!(payload["max_bitrate_kbps"], 12000);
        assert_eq!(payload["adaptive"], "none");
    }

    #[test]
    fn actual_kbps_uses_last_two_seconds_of_sent_bytes() {
        let mut c = StreamController::new(Preset::High.spec());
        let t0 = Instant::now();
        // 60 fps for ~2 s, 10 KB per frame → ~4800 kbps
        for i in 1..=120u32 {
            c.on_frame_sent(
                i,
                Duration::from_millis(5),
                10_000,
                t0 + Duration::from_millis(i as u64 * 16),
            );
        }
        let kbps = c.actual_kbps();
        assert!((4300..=5300).contains(&kbps), "kbps={kbps}");
        assert_eq!(c.state_payload()["actual_kbps"], kbps);
        assert_eq!(c.state_payload()["max_bitrate_kbps"], 25000);
        // after 3 s of silence the 2 s byte window empties (one fresh frame only)
        let t = t0 + Duration::from_millis(1920) + Duration::from_secs(3);
        c.on_frame_sent(121, Duration::from_millis(5), 10_000, t);
        assert!(c.actual_kbps() < 500, "kbps={}", c.actual_kbps());
    }

    #[test]
    fn frame_budget_is_derived_from_bitrate_and_fps() {
        assert_eq!(frame_budget_bytes(0, 60), None);
        assert_eq!(frame_budget_bytes(4000, 30), Some(16_666));
        assert_eq!(frame_budget_bytes(12000, 60), Some(25_000));
        assert_eq!(frame_budget_bytes(25000, 60), Some(52_083));
        assert_eq!(frame_budget_soft(12000, 60), Some(37_500));
        assert_eq!(frame_budget_bytes(1, 240), Some(1));
        // the controller exposes the budget of its current spec
        let c = StreamController::new(balanced());
        assert_eq!(c.frame_budget(), Some(25_000));
        assert_eq!(c.frame_budget_soft(), Some(37_500));
        let unlimited = StreamController::new(StreamSpec {
            max_bitrate_kbps: 0,
            ..balanced()
        });
        assert_eq!(unlimited.frame_budget(), None);
    }

    #[test]
    fn budget_verdict_accepts_within_burst() {
        // 12000 kbps @60 → 25000 B budget, 37500 B soft limit
        assert_eq!(judge_frame_size(12000, 60, 60, 20_000), BudgetVerdict::Accept);
        assert_eq!(judge_frame_size(12000, 60, 60, 37_500), BudgetVerdict::Accept);
        // up to 2× soft (75 KB) is accepted and paced, not re-encoded: the
        // second JPEG pass costs more fps than the byte saving is worth.
        assert_eq!(judge_frame_size(12000, 60, 60, 37_501), BudgetVerdict::AcceptPaced);
        assert_eq!(judge_frame_size(12000, 60, 60, 75_000), BudgetVerdict::AcceptPaced);
        // above 2× soft: proportional quality = floor(60 × 37500 / 75001) = 29 → floor 40
        assert_eq!(
            judge_frame_size(12000, 60, 60, 75_001),
            BudgetVerdict::Reencode { quality: 40 }
        );
        // unlimited never complains
        assert_eq!(judge_frame_size(0, 60, 60, 5_000_000), BudgetVerdict::Accept);
    }

    #[test]
    fn budget_verdict_reencodes_then_paces_never_drops() {
        // 60 KB is <= 2× soft (75 KB): paced, never re-encoded.
        assert_eq!(judge_frame_size(12000, 60, 70, 60_000), BudgetVerdict::AcceptPaced);
        // 100 KB with quality 70 → floor(70 * 37500 / 100000) = 26 → floor 40
        assert_eq!(
            judge_frame_size(12000, 60, 70, 100_000),
            BudgetVerdict::Reencode { quality: 40 }
        );
        // proportional drop never goes below 40
        assert_eq!(
            judge_frame_size(12000, 60, 70, 400_000),
            BudgetVerdict::Reencode { quality: 40 }
        );
        // already at the floor → send, and pace the next frame (0 fps bug fixed)
        assert_eq!(judge_frame_size(12000, 60, 40, 100_000), BudgetVerdict::AcceptPaced);
        // a frame still over the soft limit but under 2× soft is paced only
        assert_eq!(judge_frame_size(12000, 60, 43, 45_000), BudgetVerdict::AcceptPaced);
        // a frame within budget after the re-encode is accepted normally
        assert_eq!(judge_frame_size(12000, 60, 43, 30_000), BudgetVerdict::Accept);
    }

    #[test]
    fn pace_interval_keeps_average_within_cap() {
        // 47.8 KB frame at 12000 kbps → 47800*8/12e6 ≈ 31.9 ms (≈31 fps)
        let d = frame_pace_interval(12000, 47_800).unwrap();
        assert!(d > Duration::from_millis(31) && d < Duration::from_millis(33), "{d:?}");
        // unlimited bitrate / empty frame → no pacing
        assert_eq!(frame_pace_interval(0, 47_800), None);
        assert_eq!(frame_pace_interval(12000, 0), None);
        // a frame within the per-frame budget (25 KB @12 Mbps/60fps) needs < period
        assert!(frame_pace_interval(12000, 20_000).unwrap() < Duration::from_micros(16_667));
        let c = StreamController::new(StreamSpec { max_bitrate_kbps: 12000, ..balanced() });
        assert_eq!(c.pace_interval(47_800), Some(d));
    }

    #[test]
    fn stepdown_high_to_balanced_then_reduces_pixels_not_bitrate() {
        let mut c = StreamController::new(Preset::High.spec());
        let t0 = Instant::now();
        let mut t = t0;
        // send frames very slowly (4 frames over ~5 s → ~0.8 fps < 0.6*60)
        for _ in 0..4 {
            t += Duration::from_millis(1200);
            c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), 12_000, t);
        }
        let s = c.maybe_step_down(t).expect("should step high→balanced");
        assert_eq!(s.preset, "balanced");
        assert_eq!(c.state_payload()["adaptive"], "stepdown");

        // Slow frames at balanced keep 12 Mbps and target resolution load
        // instead of cascading to low (4 Mbps → fewer fps on motion).
        for _ in 0..4 {
            t += Duration::from_millis(1200);
            c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), 12_000, t);
        }
        let s = c.maybe_step_down(t).expect("balanced → reduced pixel load");
        assert_eq!(s.preset, "custom");
        assert_eq!((s.long_edge, s.quality, s.fps, s.max_bitrate_kbps), (720, 50, 60, 12_000));
        // The next epoch halves fps only after the pixel load is already low.
        for _ in 0..4 {
            t += Duration::from_millis(1200);
            c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), 12_000, t);
        }
        let s = c.maybe_step_down(t).expect("custom → 30 fps");
        assert_eq!(s.fps, 30);
    }

    #[test]
    fn explicit_low_preset_still_walks_its_fps_ladder() {
        let mut c = StreamController::new(Preset::Low.spec());
        let t0 = Instant::now();
        let mut t = t0;
        let mut fps_seq = vec![];
        loop {
            for _ in 0..4 {
                t += Duration::from_millis(1200);
                c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), 12_000, t);
            }
            match c.maybe_step_down(t) {
                Some(s) => fps_seq.push(s.fps),
                None => break,
            }
        }
        assert_eq!(fps_seq, vec![15, 8, 6, 4]);
        assert_eq!(c.spec().preset, "low");
        assert_eq!(c.spec().fps, 4);
    }

    #[test]
    fn stepdown_on_slow_cost_even_when_fps_is_fine() {
        let mut c = StreamController::new(Preset::High.spec());
        let t0 = Instant::now();
        let mut t = t0;
        // 60 fps worth of timestamps for >1 s (epoch cooldown), each frame
        // costing 40 ms (> 1.5 * 16.67 ms)
        for i in 0..70u32 {
            t += Duration::from_millis(16);
            c.on_frame_sent(i + 1, Duration::from_millis(40), 12_000, t);
        }
        assert!(c.actual_fps() >= 0.6 * 60.0, "fps={}", c.actual_fps());
        let s = c.maybe_step_down(t);
        assert!(s.is_some(), "slow cost must trigger stepdown");
        assert_eq!(s.unwrap().preset, "balanced");
    }

    #[test]
    fn healthy_stream_does_not_step_down() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let mut t = t0;
        for i in 0..80u32 {
            t += Duration::from_millis(16);
            c.on_frame_sent(i + 1, Duration::from_millis(6), 12_000, t);
        }
        assert!(c.actual_fps() >= 0.6 * 60.0, "fps={}", c.actual_fps());
        assert!(c.maybe_step_down(t).is_none());
    }

    #[test]
    fn thirty_fps_on_sixty_target_steps_down() {
        let mut c = StreamController::new(Preset::High.spec());
        let t0 = Instant::now();
        let mut t = t0;
        for i in 1..=40u32 {
            t += Duration::from_millis(33);
            c.on_frame_sent(i, Duration::from_millis(8), 12_000, t);
        }
        assert!(c.actual_fps() < 0.6 * 60.0);
        assert_eq!(c.maybe_step_down(t).unwrap().preset, "balanced");
    }

    #[test]
    fn idle_ticks_do_not_count_as_drops_or_step_down() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let mut t = t0;
        // healthy 60 fps for ~1 s
        for i in 1..=60u32 {
            t += Duration::from_millis(16);
            c.on_frame_sent(i, Duration::from_millis(6), 12_000, t);
        }
        assert!(c.maybe_step_down(t).is_none());
        // static screen for 5 s: every tick is Unchanged → note_idle
        for _ in 0..300 {
            t += Duration::from_millis(16);
            c.note_idle(t);
            assert!(c.maybe_step_down(t).is_none(), "idle must not step down");
        }
        assert_eq!(c.dropped(), 0);
        assert_eq!(c.state_payload()["actual_fps"], 0.0);
        // streaming resumes at full rate: still no step-down
        for i in 61..=180u32 {
            t += Duration::from_millis(16);
            c.on_frame_sent(i, Duration::from_millis(6), 12_000, t);
        }
        assert!(c.maybe_step_down(t).is_none());
    }

    #[test]
    fn idle_then_first_frame_is_not_a_slow_encoder() {
        // Regression: an idle desktop keeps `sent` empty and actual_fps 0.0;
        // the first sparse frame after that must not look like a stalled
        // 60 fps encoder and cascade the preset down to 4–8 fps.
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let mut t = t0;
        for _ in 0..120 {
            t += Duration::from_millis(16);
            c.note_idle(t);
        }
        assert!(c.maybe_step_down(t).is_none());
        t += Duration::from_millis(16);
        c.on_frame_sent(1, Duration::from_millis(6), 12_000, t);
        assert!(
            c.maybe_step_down(t).is_none(),
            "one frame after idle must not trigger step-down"
        );
    }

    #[test]
    fn keepalive_does_not_count_as_fps_but_counts_as_bytes() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        c.on_keepalive_sent(7, 20_000, t0);
        assert_eq!(c.frame_seq(), 7);
        assert_eq!(c.actual_fps(), 0.0);
        assert!(c.actual_kbps() > 0, "keepalive bytes are wire traffic");
        assert!(c.maybe_step_down(t0 + Duration::from_millis(500)).is_none());
        // Idle ticks keep arriving (static screen): each restarts the
        // measurement window, so 5 s of silence never looks like a stall.
        let mut t = t0;
        for _ in 0..300 {
            t += Duration::from_millis(16);
            c.note_idle(t);
            assert!(c.maybe_step_down(t).is_none());
        }
        assert_eq!(c.dropped(), 0);
        assert_eq!(c.actual_fps(), 0.0);
        // keepalive bytes age out of the 2 s byte window
        assert_eq!(c.actual_kbps(), 0);
    }

    #[test]
    fn budget_drops_count_as_dropped_but_never_step_down() {
        let mut c = StreamController::new(Preset::Low.spec());
        let t0 = Instant::now();
        let mut t = t0;
        // half of the frames at 30 fps are dropped by the bitrate budget
        for i in 1..=90u32 {
            t += Duration::from_millis(33);
            if i % 2 == 0 {
                c.on_frame_sent(i, Duration::from_millis(8), 15_000, t);
            } else {
                c.note_budget_drop(t);
            }
            assert!(c.maybe_step_down(t).is_none(), "budget drops must not step down");
        }
        assert_eq!(c.dropped(), 45);
        assert_eq!(c.state_payload()["dropped"], 45);
    }

    #[test]
    fn configure_resets_adaptive_and_stepdown() {
        let mut c = StreamController::new(Preset::High.spec());
        let t0 = Instant::now();
        let mut t = t0;
        for _ in 0..4 {
            t += Duration::from_millis(1200);
            c.on_frame_sent(c.frame_seq() + 1, Duration::from_millis(10), 12_000, t);
        }
        assert_eq!(c.maybe_step_down(t).unwrap().preset, "balanced");
        let changed = c
            .apply_configure(Some("high"), None, None, None, None, t)
            .unwrap();
        assert!(changed);
        assert_eq!(c.state_payload()["adaptive"], "none");
        assert_eq!(c.spec().preset, "high");
        assert_eq!(c.actual_kbps(), 0);
        // immediately after configure the controller must not step down
        assert!(c.maybe_step_down(t + Duration::from_millis(100)).is_none());
    }

    #[test]
    fn configure_with_same_values_is_not_a_change_but_resets() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let changed = c
            .apply_configure(Some("balanced"), None, None, None, None, t0)
            .unwrap();
        assert!(!changed);
        // a bitrate-only change is a change and lands as custom
        let changed = c
            .apply_configure(Some("balanced"), None, None, None, Some(8000), t0)
            .unwrap();
        assert!(changed);
        assert_eq!(c.spec().max_bitrate_kbps, 8000);
        assert_eq!(c.spec().preset, "custom");
    }

    #[test]
    fn state_due_is_rate_limited_to_one_per_second() {
        let mut c = StreamController::new(balanced());
        let t0 = Instant::now();
        let first = c.state_due(t0, false).expect("first state is due");
        assert_eq!(first["preset"], "balanced");
        assert_eq!(first["actual_kbps"], 0);
        c.on_frame_sent(1, Duration::from_millis(10), 12_000, t0 + Duration::from_millis(100));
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

    #[test]
    fn screen_available_flag_is_exposed_and_change_is_reported() {
        let mut c = StreamController::new(balanced());
        assert!(c.screen_available());
        assert_eq!(c.state_payload()["screen_available"], true);
        // Setting the same value reports no change.
        assert!(!c.set_screen_available(true));
        let t0 = Instant::now();
        let first = c.state_due(t0, false).expect("first state is due");
        assert_eq!(first["screen_available"], true);
        // Capture outage flips the flag and the next payload carries it.
        assert!(c.set_screen_available(false));
        assert!(!c.screen_available());
        let second = c
            .state_due(t0 + Duration::from_millis(1100), false)
            .expect("state due after availability change");
        assert_eq!(second["screen_available"], false);
        // Recovery flips it back.
        assert!(c.set_screen_available(true));
        let third = c
            .state_due(t0 + Duration::from_millis(2200), false)
            .expect("state due after recovery");
        assert_eq!(third["screen_available"], true);
    }
}
