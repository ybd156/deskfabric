//! Frame codec for binary screen frames (PROTOCOL.md §7, wire format v1.1).
//!
//! Layout (24-byte big-endian header + JPEG payload):
//!
//! | off | len | field           | type   | constraint                       |
//! |-----|-----|-----------------|--------|----------------------------------|
//! | 0   | 2   | magic           | bytes  | `0x52 0x44` ("RD")               |
//! | 2   | 1   | version         | u8     | `0x01`                           |
//! | 3   | 1   | flags           | u8     | bit0 KEYFRAME; bits 1..7 == 0    |
//! | 4   | 4   | seq             | u32 BE | per-session, starts at 1         |
//! | 8   | 8   | capture_ts_ms   | u64 BE | host capture time, Unix ms       |
//! | 16  | 2   | width           | u16 BE | 1..=7680                         |
//! | 18  | 2   | height          | u16 BE | 1..=7680                         |
//! | 20  | 4   | jpeg_bytes      | u32 BE | == total_len - 24, 4..=524264    |
//! | 24  | N   | jpeg            | bytes  | starts FF D8, ends FF D9         |
//!
//! Note: v1.0 of the document described `jpeg_bytes` as u16 plus a reserved
//! u16, which capped frames at 65 559 bytes. Erratum v1.1 (architect ruling,
//! proposed by relay-dev) widened it to u32 over offsets 20..23.

use crate::errors::ErrorCode;
use crate::{FRAME_FLAG_KEYFRAME, FRAME_MAGIC, FRAME_VERSION};

/// Fixed header length in bytes.
pub const FRAME_HEADER_LEN: usize = 24;
/// Smallest legal frame: 24-byte header + 4-byte minimal JPEG.
pub const MIN_FRAME_BYTES: usize = 28;
/// Largest legal frame (512 KiB, header included).
pub const MAX_FRAME_BYTES: usize = 524_288;
/// Largest legal `jpeg_bytes` value.
pub const MAX_JPEG_BYTES: usize = MAX_FRAME_BYTES - FRAME_HEADER_LEN;
/// Largest accepted `width` / `height`.
pub const MAX_FRAME_DIMENSION: u16 = 7_680;

/// Parsed 24-byte frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub version: u8,
    pub flags: u8,
    pub seq: u32,
    pub capture_ts_ms: u64,
    pub width: u16,
    pub height: u16,
    pub jpeg_bytes: u32,
}

impl FrameHeader {
    /// True when the KEYFRAME flag (bit0) is set.
    pub fn is_keyframe(&self) -> bool {
        self.flags & FRAME_FLAG_KEYFRAME != 0
    }

    /// Encode this header to its 24-byte wire form.
    pub fn encode(&self) -> [u8; FRAME_HEADER_LEN] {
        let mut out = [0u8; FRAME_HEADER_LEN];
        out[0..2].copy_from_slice(&FRAME_MAGIC);
        out[2] = self.version;
        out[3] = self.flags;
        out[4..8].copy_from_slice(&self.seq.to_be_bytes());
        out[8..16].copy_from_slice(&self.capture_ts_ms.to_be_bytes());
        out[16..18].copy_from_slice(&self.width.to_be_bytes());
        out[18..20].copy_from_slice(&self.height.to_be_bytes());
        out[20..24].copy_from_slice(&self.jpeg_bytes.to_be_bytes());
        out
    }
}

/// Why a binary frame was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// Fewer than `MIN_FRAME_BYTES` bytes.
    TooShort { len: usize },
    /// More than `MAX_FRAME_BYTES` bytes → FRAME_TOO_LARGE / close 4009.
    TooLarge { len: usize },
    BadMagic([u8; 2]),
    UnsupportedVersion(u8),
    ReservedFlags(u8),
    LengthMismatch { len: usize, jpeg_bytes: u32 },
    JpegTooSmall(u32),
    BadDimensions { width: u16, height: u16 },
    MissingJpegSoi,
    MissingJpegEoi,
}

impl FrameError {
    /// Protocol error code this rejection maps to.
    pub fn error_code(&self) -> ErrorCode {
        match self {
            FrameError::TooLarge { .. } => ErrorCode::FrameTooLarge,
            _ => ErrorCode::InvalidFrame,
        }
    }

    /// `true` when the rejection is fatal (must close the WS with 4009).
    pub fn is_fatal(&self) -> bool {
        matches!(self, FrameError::TooLarge { .. })
    }
}

impl core::fmt::Display for FrameError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FrameError::TooShort { len } => write!(f, "frame too short: {len} < {MIN_FRAME_BYTES}"),
            FrameError::TooLarge { len } => write!(f, "frame too large: {len} > {MAX_FRAME_BYTES}"),
            FrameError::BadMagic(m) => write!(f, "bad magic {m:02x?}"),
            FrameError::UnsupportedVersion(v) => write!(f, "unsupported frame version {v:#04x}"),
            FrameError::ReservedFlags(fl) => write!(f, "reserved flags set: {fl:#04x}"),
            FrameError::LengthMismatch { len, jpeg_bytes } => write!(
                f,
                "length mismatch: total {len} != 24 + jpeg_bytes {jpeg_bytes}"
            ),
            FrameError::JpegTooSmall(n) => write!(f, "jpeg_bytes {n} < 4"),
            FrameError::BadDimensions { width, height } => {
                write!(f, "bad dimensions {width}x{height}")
            }
            FrameError::MissingJpegSoi => write!(f, "JPEG payload does not start with FF D8"),
            FrameError::MissingJpegEoi => write!(f, "JPEG payload does not end with FF D9"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Validate a complete screen frame against §7 (v1.1) rules 1–3.
///
/// Order of checks matters for the error mapping: an oversized message is
/// always `TooLarge` (→ FRAME_TOO_LARGE / 4009), everything else is
/// `INVALID_FRAME`.
pub fn validate_frame(data: &[u8]) -> Result<FrameHeader, FrameError> {
    let len = data.len();
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge { len });
    }
    if len < MIN_FRAME_BYTES {
        return Err(FrameError::TooShort { len });
    }
    if data[0..2] != FRAME_MAGIC {
        return Err(FrameError::BadMagic([data[0], data[1]]));
    }
    let version = data[2];
    if version != FRAME_VERSION {
        return Err(FrameError::UnsupportedVersion(version));
    }
    let flags = data[3];
    if flags & !FRAME_FLAG_KEYFRAME != 0 {
        return Err(FrameError::ReservedFlags(flags));
    }
    let seq = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let capture_ts_ms = u64::from_be_bytes([
        data[8], data[9], data[10], data[11], data[12], data[13], data[14], data[15],
    ]);
    let width = u16::from_be_bytes([data[16], data[17]]);
    let height = u16::from_be_bytes([data[18], data[19]]);
    let jpeg_bytes = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);

    if jpeg_bytes < 4 {
        return Err(FrameError::JpegTooSmall(jpeg_bytes));
    }
    if jpeg_bytes as usize != len - FRAME_HEADER_LEN {
        return Err(FrameError::LengthMismatch { len, jpeg_bytes });
    }
    if !(1..=MAX_FRAME_DIMENSION).contains(&width) || !(1..=MAX_FRAME_DIMENSION).contains(&height) {
        return Err(FrameError::BadDimensions { width, height });
    }
    if data[24] != 0xFF || data[25] != 0xD8 {
        return Err(FrameError::MissingJpegSoi);
    }
    if data[len - 2] != 0xFF || data[len - 1] != 0xD9 {
        return Err(FrameError::MissingJpegEoi);
    }

    Ok(FrameHeader {
        version,
        flags,
        seq,
        capture_ts_ms,
        width,
        height,
        jpeg_bytes,
    })
}

/// Build a complete wire frame (header + JPEG payload).
///
/// Convenience for hosts and tests; does not validate `jpeg` (callers may
/// build deliberately invalid frames for negative tests).
pub fn build_frame(
    seq: u32,
    capture_ts_ms: u64,
    width: u16,
    height: u16,
    jpeg: &[u8],
) -> Vec<u8> {
    let header = FrameHeader {
        version: FRAME_VERSION,
        flags: FRAME_FLAG_KEYFRAME,
        seq,
        capture_ts_ms,
        width,
        height,
        jpeg_bytes: jpeg.len() as u32,
    };
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + jpeg.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(jpeg);
    out
}

/// Golden vector from PROTOCOL.md §7 (36 bytes) — wire format v1.1.
pub const GOLDEN_FRAME: [u8; 36] = [
    0x52, 0x44, 0x01, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0xA2, 0xA1, 0x26, 0xBC, 0x00,
    0x03, 0xC0, 0x02, 0x1C, 0x00, 0x00, 0x00, 0x0C, 0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46,
    0x49, 0x46, 0xFF, 0xD9,
];

/// The 12-byte pseudo-JPEG payload of [`GOLDEN_FRAME`].
pub const GOLDEN_FRAME_JPEG: [u8; 12] = [
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0xFF, 0xD9,
];

/// Expected parsed header for [`GOLDEN_FRAME`].
pub const GOLDEN_FRAME_HEADER: FrameHeader = FrameHeader {
    version: 1,
    flags: 1,
    seq: 1,
    capture_ts_ms: 1_798_000_000_000,
    width: 960,
    height: 540,
    jpeg_bytes: 12,
};
