//! H.264 encoding for the WebRTC video track.
//!
//! JPEG over the `frames` DataChannel stays the universal fallback. When the
//! browser negotiates a WebRTC video transceiver, the session loop encodes
//! captured BGRA frames here and sends Annex-B H.264 samples on the media
//! track, skipping the JPEG encode for that frame.
//!
//! On Windows the preferred backend is the GPU's Media Foundation encoder
//! (`fabric_system_codecs`): AMD AMF, Intel Quick Sync and NVIDIA NVENC all
//! expose an H.264 encoder MFT, selected by the OS. When no hardware MFT is
//! usable (or `DESKFABRIC_ENCODER=software` is set) we fall back to OpenH264.

use fabric_system_codecs::{nal, VideoEncoder as MediaFoundationEncoder, VideoSettings};
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode,
    UsageType,
};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use openh264::OpenH264API;

enum Backend {
    Software(Encoder),
    MediaFoundation(MediaFoundationEncoder),
}

/// One H.264 encoder bound to the current resolution/fps/bitrate.
pub struct H264Encoder {
    backend: Backend,
    width: usize,
    height: usize,
    fps: u32,
    kbps: u32,
    frames: u64,
    nv12: Vec<u8>,
    parameter_sets: Vec<Vec<u8>>,
}

impl H264Encoder {
    pub fn new(width: usize, height: usize, fps: u32, kbps: u32) -> Result<Self, String> {
        if width < 2 || height < 2 {
            return Err(format!("invalid H.264 dimensions {width}x{height}"));
        }
        let fps = fps.clamp(1, 120);
        let kbps = kbps.max(300);
        let requested = std::env::var("DESKFABRIC_ENCODER")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let force_software = matches!(requested.as_str(), "software" | "openh264" | "0");
        if !force_software {
            let settings = VideoSettings {
                width: width as u32,
                height: height as u32,
                fps_num: fps,
                fps_den: 1,
                bit_rate: kbps.saturating_mul(1000),
                key_interval: (fps * 2).max(30),
            };
            if let Ok(encoder) = MediaFoundationEncoder::new(settings) {
                let name = encoder.name().to_ascii_lowercase();
                let matches_request = match requested.as_str() {
                    "nvenc" => name.contains("nvidia") || name.contains("nvenc"),
                    "qsv" => name.contains("intel") || name.contains("quick sync"),
                    "amf" => name.contains("amd") || name.contains("amf"),
                    _ => true,
                };
                if encoder.hardware() && matches_request {
                    return Ok(Self {
                        backend: Backend::MediaFoundation(encoder),
                        width,
                        height,
                        fps,
                        kbps,
                        frames: 0,
                        nv12: vec![0u8; width * height * 3 / 2],
                        parameter_sets: Vec::new(),
                    });
                }
            }
        }
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .usage_type(UsageType::ScreenContentRealTime)
            .complexity(Complexity::Low)
            .skip_frames(false)
            .scene_change_detect(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames((fps * 2).max(30)));
        let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| format!("openh264 init failed: {e}"))?;
        encoder.force_intra_frame();
        Ok(Self {
            backend: Backend::Software(encoder),
            width,
            height,
            fps,
            kbps,
            frames: 0,
            nv12: Vec::new(),
            parameter_sets: Vec::new(),
        })
    }

    /// Human-readable backend name for logs / diagnostics.
    pub fn backend(&self) -> &str {
        match &self.backend {
            Backend::Software(_) => "openh264",
            Backend::MediaFoundation(encoder) => encoder.name(),
        }
    }

    /// Whether this encoder runs on the GPU rather than the CPU.
    pub fn hardware(&self) -> bool {
        matches!(self.backend, Backend::MediaFoundation(_))
    }

    pub fn matches(&self, width: usize, height: usize, fps: u32, kbps: u32) -> bool {
        self.width == width
            && self.height == height
            && self.fps == fps.clamp(1, 120)
            && self.kbps == kbps.max(300)
    }

    /// Encode one BGRA frame to an Annex-B H.264 access unit.
    pub fn encode_bgra(&mut self, bgra: &[u8], width: usize, height: usize) -> Result<Vec<u8>, String> {
        if width != self.width || height != self.height {
            return Err(format!(
                "H.264 encoder is {}x{}, got {width}x{height}",
                self.width, self.height
            ));
        }
        let need = width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "frame size overflow".to_string())?;
        if bgra.len() < need {
            return Err(format!("BGRA frame too short: {} < {need}", bgra.len()));
        }
        let data = match &mut self.backend {
            Backend::Software(encoder) => {
                let source = BgraSliceU8::new(&bgra[..need], (width, height));
                let yuv = YUVBuffer::from_bgra8_source(source);
                let stream = encoder
                    .encode(&yuv)
                    .map_err(|e| format!("openh264 encode failed: {e}"))?;
                stream.to_vec()
            }
            Backend::MediaFoundation(encoder) => {
                bgra_to_nv12(&bgra[..need], width, height, &mut self.nv12);
                let packets = encoder
                    .encode(&self.nv12, self.frames as i64)
                    .map_err(|e| format!("hardware H.264 encode failed: {e}"))?;
                if self.parameter_sets.is_empty() {
                    if let Some(config) = encoder.config() {
                        if let Some(ps) = nal::avcc(&config) {
                            self.parameter_sets = ps.sets;
                        }
                    }
                }
                let mut out = Vec::new();
                for packet in packets {
                    if packet.key && !self.parameter_sets.is_empty() {
                        for set in &self.parameter_sets {
                            out.extend_from_slice(&[0, 0, 0, 1]);
                            out.extend_from_slice(set);
                        }
                    }
                    if let Some(units) = nal::length_prefixed(&packet.data, 4) {
                        out.extend_from_slice(&nal::to_annex_b(units));
                    } else {
                        out.extend_from_slice(&[0, 0, 0, 1]);
                        out.extend_from_slice(&packet.data);
                    }
                }
                out
            }
        };
        self.frames = self.frames.saturating_add(1);
        if data.is_empty() {
            // Async Media Foundation encoders may hold the first frame back.
            return Ok(Vec::new());
        }
        Ok(data)
    }
}

/// Convert packed BGRA8 (BT.709 limited-range) to NV12: Y plane then interleaved
/// Cb/Cr at half width and height.
fn bgra_to_nv12(bgra: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
    let y_len = width * height;
    out.resize(y_len + y_len / 2, 0);
    let (y_plane, uv_plane) = out.split_at_mut(y_len);
    for y in 0..height {
        let row = y * width * 4;
        for x in 0..width {
            let i = row + x * 4;
            let b = bgra[i] as i32;
            let g = bgra[i + 1] as i32;
            let r = bgra[i + 2] as i32;
            let yv = 16 + ((47 * r + 157 * g + 16 * b + 128) >> 8);
            y_plane[y * width + x] = yv.clamp(16, 235) as u8;
        }
    }
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            let mut sb = 0i32;
            let mut sg = 0i32;
            let mut sr = 0i32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let i = ((y + dy) * width + x + dx) * 4;
                    sb += bgra[i] as i32;
                    sg += bgra[i + 1] as i32;
                    sr += bgra[i + 2] as i32;
                }
            }
            let (b, g, r) = (sb / 4, sg / 4, sr / 4);
            let u = 128 + ((-26 * r - 87 * g + 112 * b + 128) >> 8);
            let v = 128 + ((112 * r - 102 * g - 10 * b + 128) >> 8);
            let uv = (y / 2) * width + x;
            uv_plane[uv] = u.clamp(16, 240) as u8;
            uv_plane[uv + 1] = v.clamp(16, 240) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bgra_gradient(width: usize, height: usize) -> Vec<u8> {
        let mut out = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let i = (y * width + x) * 4;
                out[i] = (x * 3) as u8;
                out[i + 1] = (y * 5) as u8;
                out[i + 2] = ((x + y) * 2) as u8;
                out[i + 3] = 255;
            }
        }
        out
    }

    #[test]
    fn encodes_annexb_h264_access_unit() {
        let (w, h) = (160usize, 96usize);
        let bgra = bgra_gradient(w, h);
        let mut enc = H264Encoder::new(w, h, 60, 4000).expect("encoder");
        let mut first = Vec::new();
        for _ in 0..5 {
            first = enc.encode_bgra(&bgra, w, h).expect("frame");
            if !first.is_empty() {
                break;
            }
        }
        assert!(first.windows(4).any(|b| b == [0, 0, 0, 1]), "Annex-B start code");
        assert!(first.len() > 50, "unexpectedly tiny keyframe");
        let mut second = Vec::new();
        for _ in 0..5 {
            second = enc.encode_bgra(&bgra, w, h).expect("second frame");
            if !second.is_empty() {
                break;
            }
        }
        assert!(!second.is_empty());
        assert!(enc.matches(w, h, 60, 4000));
    }

    #[test]
    fn converts_bgra_to_nv12_planes() {
        let (w, h) = (4usize, 2usize);
        let mut bgra = vec![0u8; w * h * 4];
        for px in bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[235, 128, 128, 255]);
        }
        let mut nv12 = Vec::new();
        bgra_to_nv12(&bgra, w, h, &mut nv12);
        assert_eq!(nv12.len(), w * h * 3 / 2);
        assert!(nv12[..w * h].iter().all(|&y| y > 16 && y < 235));
        let uv = &nv12[w * h..];
        assert_eq!(uv.len(), w * h / 2);
    }
}
