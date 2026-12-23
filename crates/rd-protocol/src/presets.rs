//! Stream presets and hard clamps (PROTOCOL.md §9).

/// Stream preset (`low` / `balanced` / `high`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Low,
    Balanced,
    High,
}

/// Hard limits applied by relay validation and host clamping (§9).
pub const FPS_MIN: u8 = 1;
pub const FPS_MAX: u8 = 20;
pub const LONG_EDGE_MIN: u16 = 320;
pub const LONG_EDGE_MAX: u16 = 1920;
pub const QUALITY_MIN: u8 = 40;
pub const QUALITY_MAX: u8 = 85;

impl Preset {
    pub fn as_str(self) -> &'static str {
        match self {
            Preset::Low => "low",
            Preset::Balanced => "balanced",
            Preset::High => "high",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "low" => Some(Preset::Low),
            "balanced" => Some(Preset::Balanced),
            "high" => Some(Preset::High),
            _ => None,
        }
    }

    /// Effective parameters for this preset.
    pub fn spec(self) -> StreamSpec {
        match self {
            Preset::Low => StreamSpec {
                preset: "low",
                long_edge: 640,
                fps: 8,
                quality: 55,
            },
            Preset::Balanced => StreamSpec {
                preset: "balanced",
                long_edge: 960,
                fps: 12,
                quality: 65,
            },
            Preset::High => StreamSpec {
                preset: "high",
                long_edge: 1280,
                fps: 15,
                quality: 72,
            },
        }
    }
}

/// Concrete stream parameters. `preset` is `"low" | "balanced" | "high"` or
/// `"custom"` once any explicit override differs from the preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSpec {
    pub preset: &'static str,
    pub long_edge: u16,
    pub fps: u8,
    pub quality: u8,
}

/// Clamp raw values into the protocol's hard limits.
pub fn clamp_stream(fps: i64, long_edge: i64, quality: i64) -> (u8, u16, u8) {
    let fps = fps.clamp(FPS_MIN as i64, FPS_MAX as i64) as u8;
    let long_edge = long_edge.clamp(LONG_EDGE_MIN as i64, LONG_EDGE_MAX as i64) as u16;
    let quality = quality.clamp(QUALITY_MIN as i64, QUALITY_MAX as i64) as u8;
    (fps, long_edge, quality)
}

/// Resolve a `stream.configure` payload: an optional preset is applied first,
/// then explicit fields override, then everything is clamped to hard limits.
/// Passing `preset = Some(_)` alone always yields that preset.
pub fn apply_stream_configure(
    preset: Option<Preset>,
    fps: Option<i64>,
    long_edge: Option<i64>,
    quality: Option<i64>,
) -> StreamSpec {
    let base = preset.unwrap_or(Preset::Balanced).spec();
    let (fps, long_edge, quality) = clamp_stream(
        fps.unwrap_or(base.fps as i64),
        long_edge.unwrap_or(base.long_edge as i64),
        quality.unwrap_or(base.quality as i64),
    );
    let preset_name = match preset {
        Some(p) if p.spec().fps == fps && p.spec().long_edge == long_edge && p.spec().quality == quality => {
            p.as_str()
        }
        _ => "custom",
    };
    StreamSpec {
        preset: preset_name,
        long_edge,
        fps,
        quality,
    }
}
