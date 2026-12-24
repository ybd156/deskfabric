//! Stream presets and hard clamps (PROTOCOL.md §9).

use serde_json::Value;

/// Stream preset (`low` / `balanced` / `high`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Low,
    Balanced,
    High,
}

/// Hard limits applied by relay validation and host clamping (§9).
pub const FPS_MIN: u8 = 1;
pub const FPS_MAX: u8 = 240;
pub const LONG_EDGE_MIN: u16 = 320;
pub const LONG_EDGE_MAX: u16 = 1920;
pub const QUALITY_MIN: u8 = 40;
pub const QUALITY_MAX: u8 = 85;
/// Bitrate cap (kbps) hard limits; `0` means unlimited.
pub const BITRATE_KBPS_MIN: u32 = 0;
pub const BITRATE_KBPS_MAX: u32 = 200_000;
/// JSON key of the bitrate cap in `stream.configure` / `stream.state` / `stream`
/// objects (PROTOCOL.md §9).
pub const BITRATE_KBPS_KEY: &str = "max_bitrate_kbps";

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
                fps: 30,
                quality: 50,
                max_bitrate_kbps: 4000,
            },
            Preset::Balanced => StreamSpec {
                preset: "balanced",
                long_edge: 960,
                fps: 60,
                quality: 60,
                max_bitrate_kbps: 12000,
            },
            Preset::High => StreamSpec {
                preset: "high",
                long_edge: 1280,
                fps: 60,
                quality: 70,
                max_bitrate_kbps: 25000,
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
    /// Target bitrate cap in kbps; `0` = unlimited (PROTOCOL.md §9).
    pub max_bitrate_kbps: u32,
}

impl StreamSpec {
    /// Wire JSON object for `stream` / `stream.state` payloads (key
    /// `max_bitrate_kbps`).
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "preset": self.preset,
            "long_edge": self.long_edge,
            "fps": self.fps,
            "quality": self.quality,
            BITRATE_KBPS_KEY: self.max_bitrate_kbps,
        })
    }
}

/// Clamp raw values into the protocol's hard limits.
pub fn clamp_stream(fps: i64, long_edge: i64, quality: i64) -> (u8, u16, u8) {
    let fps = fps.clamp(FPS_MIN as i64, FPS_MAX as i64) as u8;
    let long_edge = long_edge.clamp(LONG_EDGE_MIN as i64, LONG_EDGE_MAX as i64) as u16;
    let quality = quality.clamp(QUALITY_MIN as i64, QUALITY_MAX as i64) as u8;
    (fps, long_edge, quality)
}

/// Clamp a raw bitrate cap (kbps) into the protocol's hard limits (`0` = unlimited).
pub fn clamp_bitrate_kbps(max_bitrate_kbps: i64) -> u32 {
    max_bitrate_kbps.clamp(BITRATE_KBPS_MIN as i64, BITRATE_KBPS_MAX as i64) as u32
}

/// Clamp raw values, including the bitrate cap, into the protocol's hard limits.
pub fn clamp_stream_ext(
    fps: i64,
    long_edge: i64,
    quality: i64,
    max_bitrate_kbps: i64,
) -> (u8, u16, u8, u32) {
    let (fps, long_edge, quality) = clamp_stream(fps, long_edge, quality);
    (
        fps,
        long_edge,
        quality,
        clamp_bitrate_kbps(max_bitrate_kbps),
    )
}

/// Resolve a `stream.configure` payload: an optional preset is applied first,
/// then explicit fields override, then everything is clamped to hard limits.
/// Passing `preset = Some(_)` alone always yields that preset.
pub fn apply_stream_configure(
    preset: Option<Preset>,
    fps: Option<i64>,
    long_edge: Option<i64>,
    quality: Option<i64>,
    max_bitrate_kbps: Option<i64>,
) -> StreamSpec {
    let base = preset.unwrap_or(Preset::Balanced).spec();
    let (fps, long_edge, quality, max_bitrate_kbps) = clamp_stream_ext(
        fps.unwrap_or(base.fps as i64),
        long_edge.unwrap_or(base.long_edge as i64),
        quality.unwrap_or(base.quality as i64),
        max_bitrate_kbps.unwrap_or(base.max_bitrate_kbps as i64),
    );
    let preset_name = match preset {
        Some(p) => {
            let s = p.spec();
            if s.fps == fps
                && s.long_edge == long_edge
                && s.quality == quality
                && s.max_bitrate_kbps == max_bitrate_kbps
            {
                p.as_str()
            } else {
                "custom"
            }
        }
        None => "custom",
    };
    StreamSpec {
        preset: preset_name,
        long_edge,
        fps,
        quality,
        max_bitrate_kbps,
    }
}

/// Parse a `stream.configure` / `stream.state` payload into a concrete spec
/// (PROTOCOL.md §9).
///
/// `preset` is optional (`low | balanced | high`, or `custom` = no base preset);
/// explicit fields override the base, then everything is clamped to the hard
/// limits. `max_bitrate_kbps` is optional and defaults to the base preset's
/// value (`0` = unlimited). Unknown fields are ignored; wrong types or
/// out-of-range integers are rejected.
pub fn parse_stream_configure(payload: &Value) -> Result<StreamSpec, String> {
    let Some(obj) = payload.as_object() else {
        return Err("stream payload must be an object".to_string());
    };
    let preset = match obj.get("preset") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s == "custom" => None,
        Some(Value::String(s)) => match Preset::parse(s) {
            Some(p) => Some(p),
            None => return Err("preset must be low|balanced|high".to_string()),
        },
        Some(_) => return Err("preset must be a string".to_string()),
    };
    let field = |name: &str, lo: i64, hi: i64| -> Result<Option<i64>, String> {
        match obj.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => match v.as_i64() {
                Some(n) if n >= lo && n <= hi => Ok(Some(n)),
                _ => Err(format!("{name} must be an integer in {lo}..{hi}")),
            },
        }
    };
    let fps = field("fps", FPS_MIN as i64, FPS_MAX as i64)?;
    let long_edge = field("long_edge", LONG_EDGE_MIN as i64, LONG_EDGE_MAX as i64)?;
    let quality = field("quality", QUALITY_MIN as i64, QUALITY_MAX as i64)?;
    let max_bitrate_kbps = field(
        BITRATE_KBPS_KEY,
        BITRATE_KBPS_MIN as i64,
        BITRATE_KBPS_MAX as i64,
    )?;
    Ok(apply_stream_configure(
        preset,
        fps,
        long_edge,
        quality,
        max_bitrate_kbps,
    ))
}
