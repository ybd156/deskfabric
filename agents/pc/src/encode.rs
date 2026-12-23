//! BGRA capture buffers → RGB → JPEG via the `image` crate.

/// Convert top-down BGRA bytes (from the capture backend) into packed RGB8.
pub fn bgra_to_rgb(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let px = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "image too large".to_string())?;
    if bgra.len() < px * 4 {
        return Err(format!(
            "bgra buffer too short: {} < {}",
            bgra.len(),
            px * 4
        ));
    }
    let mut rgb = vec![0u8; px * 3];
    for (src, dst) in bgra[..px * 4].chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
    }
    Ok(rgb)
}

/// Encode packed RGB8 as baseline JPEG with the given quality (1..=100).
pub fn encode_jpeg_rgb(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("zero frame size".into());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(3))
        .ok_or_else(|| "image too large".to_string())?;
    if rgb.len() != expected {
        return Err(format!("rgb buffer size {} != {}", rgb.len(), expected));
    }
    let mut out = Vec::with_capacity(expected / 8 + 1024);
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
    enc.encode(rgb, width, height, image::ExtendedColorType::Rgb8)
        .map_err(|e| format!("jpeg encode failed: {e}"))?;
    Ok(out)
}

/// Convenience: BGRA → JPEG in one step (used by self-test benchmarks).
pub fn encode_jpeg_bgra(bgra: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, String> {
    let rgb = bgra_to_rgb(bgra, width, height)?;
    encode_jpeg_rgb(&rgb, width, height, quality)
}

/// Nearest-neighbour downscale of packed RGB8 (width/height are target dims).
/// Only used by synthetic unit tests; real frames are scaled by GDI `StretchBlt`.
pub fn resize_rgb_nearest(rgb: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 3];
    for y in 0..dh {
        let sy = ((y as u64 * sh as u64) / dh.max(1) as u64) as u32;
        for x in 0..dw {
            let sx = ((x as u64 * sw as u64) / dw.max(1) as u64) as u32;
            let si = ((sy * sw + sx) as usize) * 3;
            let di = ((y * dw + x) as usize) * 3;
            out[di..di + 3].copy_from_slice(&rgb[si..si + 3]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_rgb_swizzles() {
        let bgra = [1u8, 2, 3, 4, 10, 20, 30, 40];
        let rgb = bgra_to_rgb(&bgra, 2, 1).unwrap();
        assert_eq!(rgb, vec![3, 2, 1, 30, 20, 10]);
        assert!(bgra_to_rgb(&bgra[..6], 2, 1).is_err());
    }

    #[test]
    fn jpeg_roundtrip_has_soi_eoi_and_dimensions() {
        // 64x48 two-tone image.
        let (w, h) = (64u32, 48u32);
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                let (r, g, b) = if x < w / 2 { (200, 40, 40) } else { (30, 60, 210) };
                rgb[i] = r;
                rgb[i + 1] = g;
                rgb[i + 2] = b;
            }
        }
        let jpg = encode_jpeg_rgb(&rgb, w, h, 70).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);
        let img = image::load_from_memory(&jpg).unwrap();
        assert_eq!((img.width(), img.height()), (w, h));
        let decoded = img.to_rgb8();
        let center_left = decoded.get_pixel(8, 24);
        let center_right = decoded.get_pixel(56, 24);
        assert!(center_left[0] > 150 && center_left[2] < 90, "{center_left:?}");
        assert!(center_right[2] > 150 && center_right[0] < 90, "{center_right:?}");
    }

    #[test]
    fn jpeg_quality_changes_size() {
        let (w, h) = (160u32, 90u32);
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for (i, b) in rgb.iter_mut().enumerate() {
            *b = ((i * 37 + (i / w as usize) * 11) % 256) as u8;
        }
        let lo = encode_jpeg_rgb(&rgb, w, h, 40).unwrap().len();
        let mid = encode_jpeg_rgb(&rgb, w, h, 65).unwrap().len();
        let hi = encode_jpeg_rgb(&rgb, w, h, 85).unwrap().len();
        assert!(lo < mid && mid < hi, "sizes {lo} {mid} {hi}");
    }

    #[test]
    fn rejects_bad_inputs() {
        assert!(encode_jpeg_rgb(&[0; 3], 0, 1, 70).is_err());
        assert!(encode_jpeg_rgb(&[0; 5], 2, 2, 70).is_err());
        assert!(encode_jpeg_bgra(&[0; 8], 2, 2, 70).is_err());
    }

    #[test]
    fn nearest_resize_dims() {
        let rgb = vec![9u8; 4 * 4 * 3];
        let out = resize_rgb_nearest(&rgb, 4, 4, 2, 2);
        assert_eq!(out.len(), 2 * 2 * 3);
        assert!(out.iter().all(|&v| v == 9));
    }
}
