//! `rd-protocol` — wire protocol constants and validation shared by every Rust
//! component of the remote-desktop MVP.
//!
//! Source of truth: `docs/PROTOCOL.md` (v1, frozen; wire format **v1.1** after
//! the §7 `jpeg_bytes` u16→u32 erratum). The `proto` field stays `1`.
//!
//! This crate is deliberately free of async runtimes and platform APIs so it
//! can be embedded in the relay, the PC agent, WASM and (compiled as a cdylib)
//! reached from Android/iOS through JNI/UniFFI.

pub mod envelope;
pub mod errors;
pub mod frame;
pub mod input;
pub mod presets;

pub use envelope::{Envelope, EnvelopeError};
pub use errors::{close_code, ErrorCode};
pub use frame::{
    build_frame, validate_frame, FrameError, FrameHeader, FRAME_HEADER_LEN, MAX_FRAME_BYTES,
    MAX_JPEG_BYTES, MIN_FRAME_BYTES,
};
pub use input::{
    validate_action_value, ActionError, InputAction, KeyAction, PointerButton, KEY_CODES,
    MODIFIER_CODES,
};
pub use presets::{
    apply_stream_configure, clamp_bitrate_kbps, clamp_stream, clamp_stream_ext,
    parse_stream_configure, Preset, StreamSpec, BITRATE_KBPS_KEY, BITRATE_KBPS_MAX,
    BITRATE_KBPS_MIN, FPS_MAX, FPS_MIN, LONG_EDGE_MAX, LONG_EDGE_MIN, QUALITY_MAX, QUALITY_MIN,
};

/// Wire protocol version carried in `hello.payload.proto`.
pub const PROTO_VERSION: u8 = 1;

/// Frame header magic (offset 0..2, ASCII `"RD"`).
pub const FRAME_MAGIC: [u8; 2] = [0x52, 0x44];
/// Frame header version byte (offset 2).
pub const FRAME_VERSION: u8 = 0x01;
/// `flags` bit0: KEYFRAME (MJPEG every frame is a full frame → always set by hosts).
pub const FRAME_FLAG_KEYFRAME: u8 = 0x01;

// ---- limits (PROTOCOL.md §2.2 / §7 / §8) ---------------------------------

/// Maximum UTF-8 JSON control frame accepted over WS (64 KiB).
pub const MAX_CONTROL_BYTES: usize = 65_536;
/// Transport-level single WS message hard limit (1 MiB).
pub const WS_MESSAGE_LIMIT_BYTES: usize = 1_048_576;
/// `hello` must arrive within this many milliseconds of the WS upgrade.
pub const HELLO_TIMEOUT_MS: u64 = 5_000;
/// Relay sends a WS Ping every this many milliseconds.
pub const HEARTBEAT_INTERVAL_MS: u64 = 10_000;
/// No inbound frame for this long → close 4012 HEARTBEAT_TIMEOUT.
pub const HEARTBEAT_TIMEOUT_MS: u64 = 30_000;
/// Host must answer `session.invite` within this many milliseconds.
pub const INVITE_TIMEOUT_MS: u64 = 30_000;
/// Per-session input rate limit (messages / second) and burst.
pub const MAX_INPUT_MSG_PER_SEC: u32 = 60;
pub const INPUT_BURST: u32 = 120;
/// Per-controller outbound queue: at most this many binary frames ...
pub const MAX_QUEUED_FRAMES: usize = 8;
/// ... and at most this many bytes (drop-oldest when exceeded).
pub const MAX_QUEUED_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Invalid frames allowed per connection within `INVALID_FRAME_WINDOW_MS`
/// before the connection is closed with 4003.
pub const INVALID_FRAME_BURST: u32 = 10;
pub const INVALID_FRAME_WINDOW_MS: u64 = 10_000;
/// At most one `INVALID_FRAME` error frame per sender per this interval.
pub const INVALID_FRAME_ERROR_INTERVAL_MS: u64 = 1_000;
/// Pairing code TTL and attempt budget.
pub const PAIR_CODE_TTL_MS: u64 = 300_000;
pub const PAIR_CODE_MAX_ATTEMPTS: u32 = 5;
