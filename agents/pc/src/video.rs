//! Software H.264 encoding for the WebRTC video track (OpenH264).
//!
//! JPEG over the `frames` DataChannel stays the universal fallback. When the
//! browser negotiates a WebRTC video transceiver, the session loop encodes
//! captured BGRA frames here and sends Annex-B H.264 samples on the media
//! track, skipping the JPEG encode for that frame.

use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode,
    UsageType,
};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use openh264::OpenH264API;

/// One OpenH264 encoder bound to the current resolution/fps/bitrate.
pub struct H264Encoder {
    encoder: Encoder,
    width: usize,
    height: usize,
    fps: u32,
    kbps: u32,
    frames: u64,
}

impl H264Encoder {
    pub fn new(width: usize, height: usize, fps: u32, kbps: u32) -> Result<Self, String> {
        if width < 2 || height < 2 {
            return Err(format!("invalid H.264 dimensions {width}x{height}"));
        }
        let fps = fps.clamp(1, 120);
        let kbps = kbps.max(300);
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
            encoder,
            width,
            height,
            fps,
            kbps,
            frames: 0,
        })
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
        let source = BgraSliceU8::new(&bgra[..need], (width, height));
        let yuv = YUVBuffer::from_bgra8_source(source);
        let stream = self
            .encoder
            .encode(&yuv)
            .map_err(|e| format!("openh264 encode failed: {e}"))?;
        let data = stream.to_vec();
        if data.is_empty() {
            return Err("openh264 returned an empty bitstream".to_string());
        }
        self.frames = self.frames.saturating_add(1);
        Ok(data)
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
        let first = enc.encode_bgra(&bgra, w, h).expect("first frame");
        assert!(first.windows(4).any(|b| b == [0, 0, 0, 1]), "Annex-B start code");
        assert!(first.len() > 50, "unexpectedly tiny keyframe");
        let second = enc.encode_bgra(&bgra, w, h).expect("second frame");
        assert!(!second.is_empty());
        assert!(enc.matches(w, h, 60, 4000));
    }
}
