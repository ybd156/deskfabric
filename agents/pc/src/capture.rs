//! Screen capture backends.
//!
//! * **DXGI Desktop Duplication** (`scrap` crate, Windows): the preferred path. It
//!   returns a new BGRA frame only when the desktop actually changed, and reports
//!   `FrameSource::Unchanged` (scrap `WouldBlock`) on a static screen instead of
//!   burning CPU. Frames are scaled to the target long edge by [`scale_bgra`]
//!   (box filter for downscale, nearest neighbour for upscale). Ceiling: 60 fps
//!   (the DXGI duplication presentation rate).
//! * **GDI** (`GetDC(NULL)` → `BitBlt`/`StretchBlt` into a top-down 32-bit DIB
//!   section, then copied into a BGRA `Vec<u8>`): always available fallback,
//!   used when DXGI cannot initialize (no desktop, RDP session, old driver,
//!   secure desktop, ...). Ceiling: 30 fps (full-screen StretchBlt HALFTONE is
//!   expensive; see docs/spikes/pc.md).

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::GetLastError;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, SetBrushOrgEx,
    SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
    DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HGDIOBJ, RGBQUAD, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

/// One capture result.
pub enum FrameSource {
    /// New pixels: top-down BGRA, `width * height * 4` bytes.
    Fresh {
        width: u32,
        height: u32,
        bgra: Vec<u8>,
    },
    /// Source reported "no new frame" (e.g. static DXGI screen). The stream layer
    /// re-sends the last encoded frame instead of capturing again.
    Unchanged,
}

/// Capture backend abstraction (GDI in production, `FakeCapture` in tests).
pub trait CaptureBackend: Send {
    fn name(&self) -> &'static str;
    /// Full-resolution source size (physical px of the capture region).
    fn source_size(&self) -> (u32, u32);
    /// Current output size after scaling to the target long edge.
    fn output_size(&self) -> (u32, u32);
    /// Change the target long edge (already clamped by the stream policy).
    fn set_target(&mut self, long_edge: u16) -> Result<(), String>;
    /// Capture one frame, already scaled to `output_size()`.
    fn capture(&mut self) -> Result<FrameSource, String>;
}

/// Scale `(w, h)` down so the long edge equals `long_edge` (floor, min 1).
/// Never upscales: if the source already fits, it is returned unchanged.
pub fn fit_long_edge(w: u32, h: u32, long_edge: u16) -> (u32, u32) {
    let w = w.max(1);
    let h = h.max(1);
    let m = w.max(h);
    let le = long_edge.max(1) as u32;
    if m <= le {
        return (w, h);
    }
    let nw = ((w as u64 * le as u64) / m as u64).max(1) as u32;
    let nh = ((h as u64 * le as u64) / m as u64).max(1) as u32;
    (nw, nh)
}

/// Capture rate ceiling advertised to controllers for a backend name.
/// DXGI Desktop Duplication runs at the desktop presentation rate (60 fps);
/// the GDI `StretchBlt` fallback is capped at 30 fps; `"none"` has no capture.
pub fn max_fps_for(backend: &str) -> u8 {
    match backend {
        "dxgi" => 60,
        "gdi" => 30,
        _ => 0,
    }
}

/// Source block `[a, b)` of destination pixel `d` when mapping `n_src` samples
/// onto `n_dst` samples. Always non-empty.
fn box_span(d: usize, n_dst: usize, n_src: usize) -> (usize, usize) {
    let a = (d * n_src / n_dst).min(n_src - 1);
    let b = (((d + 1) * n_src / n_dst).max(a + 1)).min(n_src);
    (a, b)
}

/// Resize top-down BGRA pixels from `sw×sh` to `dw×dh`.
///
/// Downscale uses a separable box (area average) filter — good antialiasing at
/// the 1.3×–3× ratios the presets produce, and integer-only per-pixel work.
/// Upscale uses nearest neighbour (the presets never upscale; this only keeps
/// the function total). Alpha is forced to 255 (JPEG drops it anyway).
pub fn scale_bgra(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Vec::new();
    }
    let need = sw * sh * 4;
    if src.len() < need {
        return Vec::new();
    }
    if (sw, sh) == (dw, dh) {
        return src[..need].to_vec();
    }

    // Horizontal pass: sw×sh → dw×sh
    let mut tmp = vec![0u8; dw * sh * 4];
    for y in 0..sh {
        let src_row = &src[y * sw * 4..(y + 1) * sw * 4];
        let dst_row = &mut tmp[y * dw * 4..(y + 1) * dw * 4];
        if dw <= sw {
            for x in 0..dw {
                let (a, b) = box_span(x, dw, sw);
                let mut s = [0u32; 3];
                for i in a..b {
                    let p = &src_row[i * 4..i * 4 + 3];
                    s[0] += p[0] as u32;
                    s[1] += p[1] as u32;
                    s[2] += p[2] as u32;
                }
                let n = (b - a) as u32;
                let o = &mut dst_row[x * 4..x * 4 + 4];
                o[0] = (s[0] / n) as u8;
                o[1] = (s[1] / n) as u8;
                o[2] = (s[2] / n) as u8;
                o[3] = 255;
            }
        } else {
            for x in 0..dw {
                let i = (x * sw / dw).min(sw - 1);
                dst_row[x * 4..x * 4 + 4].copy_from_slice(&src_row[i * 4..i * 4 + 4]);
                dst_row[x * 4 + 3] = 255;
            }
        }
    }

    // Vertical pass: dw×sh → dw×dh
    let mut out = vec![0u8; dw * dh * 4];
    if dh <= sh {
        for y in 0..dh {
            let (a, b) = box_span(y, dh, sh);
            let n = (b - a) as u32;
            for x in 0..dw {
                let mut s = [0u32; 3];
                for j in a..b {
                    let p = &tmp[(j * dw + x) * 4..(j * dw + x) * 4 + 3];
                    s[0] += p[0] as u32;
                    s[1] += p[1] as u32;
                    s[2] += p[2] as u32;
                }
                let o = &mut out[(y * dw + x) * 4..(y * dw + x) * 4 + 4];
                o[0] = (s[0] / n) as u8;
                o[1] = (s[1] / n) as u8;
                o[2] = (s[2] / n) as u8;
                o[3] = 255;
            }
        }
    } else {
        for y in 0..dh {
            let j = (y * sh / dh).min(sh - 1);
            out[y * dw * 4..(y + 1) * dw * 4].copy_from_slice(&tmp[j * dw * 4..(j + 1) * dw * 4]);
            for x in 0..dw {
                out[(y * dw + x) * 4 + 3] = 255;
            }
        }
    }
    out
}

struct Dib {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut c_void,
}

impl Dib {
    fn create(width: u32, height: u32) -> Result<Dib, String> {
        unsafe {
            let screen = GetDC(None);
            if screen.0.is_null() {
                return Err("GetDC(NULL) failed".into());
            }
            let mem_dc = CreateCompatibleDC(Some(screen));
            if mem_dc.0.is_null() {
                ReleaseDC(None, screen);
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    // Negative height = top-down DIB (row 0 is the top of the screen).
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD::default(); 1],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(screen), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(b) if !b.0.is_null() && !bits.is_null() => b,
                other => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen);
                    return Err(format!("CreateDIBSection({width}x{height}) failed: {other:?}"));
                }
            };
            let old_obj = SelectObject(mem_dc, HGDIOBJ(bitmap.0));
            ReleaseDC(None, screen);
            Ok(Dib {
                mem_dc,
                bitmap,
                old_obj,
                bits,
            })
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.0.is_null() {
                SelectObject(self.mem_dc, self.old_obj);
            }
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

/// GDI capture of the primary monitor at physical resolution.
pub struct GdiCapture {
    full_w: u32,
    full_h: u32,
    target_long_edge: u16,
    out_w: u32,
    out_h: u32,
    dib: Dib,
}

// GDI handles are process-wide and this capture object is only used from one task at a
// time; the raw pointer into the DIB section stays valid for the lifetime of `dib`.
unsafe impl Send for GdiCapture {}

impl GdiCapture {
    pub fn new(target_long_edge: u16) -> Result<GdiCapture, String> {
        let (full_w, full_h) = primary_size();
        if full_w == 0 || full_h == 0 {
            return Err(format!("invalid primary screen size {full_w}x{full_h}"));
        }
        let (out_w, out_h) = fit_long_edge(full_w, full_h, target_long_edge);
        let dib = Dib::create(out_w, out_h)?;
        Ok(GdiCapture {
            full_w,
            full_h,
            target_long_edge,
            out_w,
            out_h,
            dib,
        })
    }

    fn rebuild(&mut self, long_edge: u16) -> Result<(), String> {
        let (out_w, out_h) = fit_long_edge(self.full_w, self.full_h, long_edge);
        let dib = Dib::create(out_w, out_h)?;
        self.dib = dib;
        self.out_w = out_w;
        self.out_h = out_h;
        self.target_long_edge = long_edge;
        Ok(())
    }
}

fn primary_size() -> (u32, u32) {
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(0) as u32;
        let h = GetSystemMetrics(SM_CYSCREEN).max(0) as u32;
        (w, h)
    }
}

impl CaptureBackend for GdiCapture {
    fn name(&self) -> &'static str {
        "gdi"
    }

    fn source_size(&self) -> (u32, u32) {
        (self.full_w, self.full_h)
    }

    fn output_size(&self) -> (u32, u32) {
        (self.out_w, self.out_h)
    }

    fn set_target(&mut self, long_edge: u16) -> Result<(), String> {
        if long_edge == self.target_long_edge {
            return Ok(());
        }
        self.rebuild(long_edge)
    }

    fn capture(&mut self) -> Result<FrameSource, String> {
        unsafe {
            let screen = GetDC(None);
            if screen.0.is_null() {
                return Err("GetDC(NULL) failed".into());
            }
            let result = if (self.out_w, self.out_h) == (self.full_w, self.full_h) {
                BitBlt(
                    self.dib.mem_dc,
                    0,
                    0,
                    self.out_w as i32,
                    self.out_h as i32,
                    Some(screen),
                    0,
                    0,
                    SRCCOPY | CAPTUREBLT,
                )
                .map_err(|e| format!("BitBlt failed: {e}"))
            } else {
                SetStretchBltMode(self.dib.mem_dc, HALFTONE);
                let _ = SetBrushOrgEx(self.dib.mem_dc, 0, 0, None);
                let ok = StretchBlt(
                    self.dib.mem_dc,
                    0,
                    0,
                    self.out_w as i32,
                    self.out_h as i32,
                    Some(screen),
                    0,
                    0,
                    self.full_w as i32,
                    self.full_h as i32,
                    SRCCOPY | CAPTUREBLT,
                );
                if ok.as_bool() {
                    Ok(())
                } else {
                    Err(format!("StretchBlt failed: {}", GetLastError().0))
                }
            };
            ReleaseDC(None, screen);
            result?;
        }
        let len = (self.out_w as usize) * (self.out_h as usize) * 4;
        let mut bgra = vec![0u8; len];
        unsafe {
            std::ptr::copy_nonoverlapping(self.dib.bits as *const u8, bgra.as_mut_ptr(), len);
        }
        Ok(FrameSource::Fresh {
            width: self.out_w,
            height: self.out_h,
            bgra,
        })
    }
}

#[cfg(windows)]
mod dxgi {
    use super::*;
    use scrap::{Capturer, Display};
    use std::io::ErrorKind;

    /// DXGI Desktop Duplication capture of the primary monitor (`scrap` 0.5).
    pub struct DxgiCapture {
        capturer: Capturer,
        full_w: u32,
        full_h: u32,
        target_long_edge: u16,
        out_w: u32,
        out_h: u32,
    }

    // The capturer owns COM objects that are created and used only on the task
    // that owns the capture backend (one session at a time, same as GDI).
    unsafe impl Send for DxgiCapture {}

    impl DxgiCapture {
        pub fn new(target_long_edge: u16) -> Result<DxgiCapture, String> {
            let display =
                Display::primary().map_err(|e| format!("DXGI display unavailable: {e}"))?;
            let full_w = display.width() as u32;
            let full_h = display.height() as u32;
            if full_w == 0 || full_h == 0 {
                return Err(format!("invalid DXGI display size {full_w}x{full_h}"));
            }
            let capturer =
                Capturer::new(display).map_err(|e| format!("DXGI capturer init failed: {e}"))?;
            let (out_w, out_h) = fit_long_edge(full_w, full_h, target_long_edge);
            Ok(DxgiCapture {
                capturer,
                full_w,
                full_h,
                target_long_edge,
                out_w,
                out_h,
            })
        }

        /// Rebuild the duplication interface after `DXGI_ERROR_ACCESS_LOST`
        /// (display mode change, desktop switch, lock screen).
        fn reinit(&mut self) -> Result<(), String> {
            let display =
                Display::primary().map_err(|e| format!("DXGI display unavailable: {e}"))?;
            let full_w = display.width() as u32;
            let full_h = display.height() as u32;
            if full_w == 0 || full_h == 0 {
                return Err(format!("invalid DXGI display size {full_w}x{full_h}"));
            }
            let capturer =
                Capturer::new(display).map_err(|e| format!("DXGI capturer reinit failed: {e}"))?;
            self.capturer = capturer;
            self.full_w = full_w;
            self.full_h = full_h;
            let (out_w, out_h) = fit_long_edge(full_w, full_h, self.target_long_edge);
            self.out_w = out_w;
            self.out_h = out_h;
            Ok(())
        }

        fn next_frame(&mut self) -> Result<FrameSource, String> {
            // `frame()` borrows the capturer, so the pixels are copied out
            // before anything else touches `self` (width/height/reinit).
            let mut retried = false;
            loop {
                let sw = self.capturer.width() as u32;
                let sh = self.capturer.height() as u32;
                let need = (sw as usize) * (sh as usize) * 4;
                let got: Result<Vec<u8>, std::io::Error> = match self.capturer.frame() {
                    Ok(f) => Ok(f[..f.len().min(need)].to_vec()),
                    Err(e) => Err(e),
                };
                match got {
                    Ok(src) => {
                        if sw == 0 || sh == 0 || src.len() < need {
                            return Err(format!(
                                "DXGI frame size mismatch: {} bytes for {sw}x{sh}",
                                src.len()
                            ));
                        }
                        let (ow, oh) = (self.out_w, self.out_h);
                        let bgra = scale_bgra(&src, sw, sh, ow, oh);
                        if bgra.is_empty() {
                            return Err(format!(
                                "DXGI scale {sw}x{sh} → {ow}x{oh} produced no pixels"
                            ));
                        }
                        return Ok(FrameSource::Fresh {
                            width: ow,
                            height: oh,
                            bgra,
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        return Ok(FrameSource::Unchanged)
                    }
                    Err(e) => {
                        if retried {
                            return Err(format!("DXGI frame failed: {e}"));
                        }
                        // ACCESS_LOST & friends: rebuild once and retry.
                        self.reinit()?;
                        retried = true;
                    }
                }
            }
        }
    }

    impl CaptureBackend for DxgiCapture {
        fn name(&self) -> &'static str {
            "dxgi"
        }

        fn source_size(&self) -> (u32, u32) {
            (self.full_w, self.full_h)
        }

        fn output_size(&self) -> (u32, u32) {
            (self.out_w, self.out_h)
        }

        fn set_target(&mut self, long_edge: u16) -> Result<(), String> {
            self.target_long_edge = long_edge;
            let (out_w, out_h) = fit_long_edge(self.full_w, self.full_h, long_edge);
            self.out_w = out_w;
            self.out_h = out_h;
            Ok(())
        }

        fn capture(&mut self) -> Result<FrameSource, String> {
            self.next_frame()
        }
    }
}

/// Create the best available capture backend for `target_long_edge`: DXGI
/// Desktop Duplication when it initializes, otherwise the GDI fallback (the
/// DXGI error is returned as the fallback reason for logging).
pub fn create_best(
    target_long_edge: u16,
) -> Result<(Box<dyn CaptureBackend>, Option<String>), String> {
    #[cfg(windows)]
    {
        match dxgi::DxgiCapture::new(target_long_edge) {
            Ok(cap) => return Ok((Box::new(cap), None)),
            Err(reason) => match GdiCapture::new(target_long_edge) {
                Ok(gdi) => return Ok((Box::new(gdi), Some(reason))),
                Err(gdi_err) => {
                    return Err(format!(
                        "no capture backend available (DXGI: {reason}; GDI: {gdi_err})"
                    ))
                }
            },
        }
    }
    #[cfg(not(windows))]
    {
        Err("no capture backend on this platform".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_long_edge_downsizes_only() {
        assert_eq!(fit_long_edge(2560, 1600, 960), (960, 600));
        assert_eq!(fit_long_edge(2560, 1600, 1280), (1280, 800));
        assert_eq!(fit_long_edge(2560, 1600, 640), (640, 400));
        assert_eq!(fit_long_edge(1920, 1080, 1920), (1920, 1080));
        assert_eq!(fit_long_edge(800, 600, 1920), (800, 600));
        assert_eq!(fit_long_edge(3000, 1000, 960), (960, 320));
        assert_eq!(fit_long_edge(1, 5000, 640), (1, 640));
    }

    #[test]
    fn gdi_capture_smoke_and_target_change() {
        let _ = crate::dpi::enable_per_monitor_v2();
        let mut cap = GdiCapture::new(960).unwrap();
        let (sw, sh) = cap.source_size();
        let (ow, oh) = cap.output_size();
        assert!(sw >= 320 && sh >= 200, "{sw}x{sh}");
        assert_eq!((ow, oh), fit_long_edge(sw, sh, 960));
        assert_eq!(cap.name(), "gdi");

        let f1 = cap.capture().unwrap();
        match f1 {
            FrameSource::Fresh { width, height, bgra } => {
                assert_eq!((width, height), (ow, oh));
                assert_eq!(bgra.len(), (ow as usize) * (oh as usize) * 4);
                // Alpha channel is undefined for GDI DIBs; RGB pixels must not be all zero
                // on a live desktop (a fully black frame would mean secure desktop/lock).
                let non_black = bgra
                    .chunks_exact(4)
                    .filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0)
                    .count();
                assert!(non_black > 0, "captured frame is entirely black");
            }
            FrameSource::Unchanged => panic!("GDI capture never reports Unchanged"),
        }

        cap.set_target(640).unwrap();
        assert_eq!(cap.output_size(), fit_long_edge(sw, sh, 640));
        let f2 = cap.capture().unwrap();
        match f2 {
            FrameSource::Fresh { width, height, bgra } => {
                assert_eq!((width, height), cap.output_size());
                assert_eq!(bgra.len(), (width as usize) * (height as usize) * 4);
            }
            FrameSource::Unchanged => panic!("GDI capture never reports Unchanged"),
        }
        // Same target again is a no-op.
        cap.set_target(640).unwrap();
        assert_eq!(cap.output_size(), fit_long_edge(sw, sh, 640));
    }

    #[test]
    fn max_fps_matches_backend() {
        assert_eq!(max_fps_for("dxgi"), 60);
        assert_eq!(max_fps_for("gdi"), 30);
        assert_eq!(max_fps_for("none"), 0);
    }

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            v.extend_from_slice(&px);
        }
        v
    }

    #[test]
    fn scale_bgra_downscale_is_box_average() {
        // 4×2 image: columns 0..2 red, columns 2..4 blue → 2×1
        let mut src = Vec::new();
        for _y in 0..2u32 {
            for x in 0..4u32 {
                if x < 2 {
                    src.extend_from_slice(&[0, 0, 200, 255]); // B,G,R,A
                } else {
                    src.extend_from_slice(&[200, 0, 0, 255]);
                }
            }
        }
        let out = scale_bgra(&src, 4, 2, 2, 1);
        assert_eq!(out.len(), 2 * 1 * 4);
        // destination 0 = source columns 0..2 (pure red), 1 = columns 2..4 (blue)
        assert_eq!(&out[0..3], &[0, 0, 200]);
        assert_eq!(&out[4..7], &[200, 0, 0]);
        assert_eq!(out[3], 255);
        assert_eq!(out[7], 255);

        // 2×2 mid-grey → 1×1 keeps the value
        let g = solid(2, 2, [100, 100, 100, 255]);
        let out = scale_bgra(&g, 2, 2, 1, 1);
        assert_eq!(out, vec![100, 100, 100, 255]);
    }

    #[test]
    fn scale_bgra_handles_odd_ratios_and_upscale() {
        // 5×3 → 3×2: every output pixel is the average of its source block.
        let mut src = Vec::new();
        for y in 0..3u32 {
            for x in 0..5u32 {
                src.extend_from_slice(&[(x * 10) as u8, (y * 10) as u8, 0, 255]);
            }
        }
        let out = scale_bgra(&src, 5, 3, 3, 2);
        assert_eq!(out.len(), 3 * 2 * 4);
        // dest x=0 covers source columns 0..1 (x=0 → B=0), dest x=2 covers 3..5 (B=35)
        assert_eq!(out[0], 0);
        assert_eq!(out[2 * 4], 35);
        // alpha is forced opaque
        assert!(out.chunks_exact(4).all(|p| p[3] == 255));

        // upscale uses nearest neighbour: 2×1 → 4×1 duplicates columns
        let two = vec![10, 0, 0, 255, 0, 0, 10, 255];
        let up = scale_bgra(&two, 2, 1, 4, 1);
        assert_eq!(up.len(), 16);
        assert_eq!(&up[0..4], &[10, 0, 0, 255]);
        assert_eq!(&up[4..8], &[10, 0, 0, 255]);
        assert_eq!(&up[8..12], &[0, 0, 10, 255]);
        assert_eq!(&up[12..16], &[0, 0, 10, 255]);

        // degenerate / short input never panics
        assert!(scale_bgra(&[], 4, 4, 2, 2).is_empty());
        assert!(scale_bgra(&[1, 2, 3], 4, 4, 2, 2).is_empty());
    }

    #[test]
    fn create_best_reports_a_usable_backend() {
        let _ = crate::dpi::enable_per_monitor_v2();
        let (mut cap, fallback) = create_best(960).expect("some capture backend must work");
        let name = cap.name();
        assert!(name == "dxgi" || name == "gdi", "backend={name}");
        if name == "dxgi" {
            assert!(fallback.is_none(), "fallback reason on a DXGI backend: {fallback:?}");
        } else {
            assert!(fallback.is_some(), "GDI fallback must explain why DXGI failed");
        }
        let (sw, sh) = cap.source_size();
        let (ow, oh) = cap.output_size();
        assert!(sw >= 320 && sh >= 200, "{sw}x{sh}");
        assert_eq!((ow, oh), fit_long_edge(sw, sh, 960));
        match cap.capture() {
            Ok(FrameSource::Fresh { width, height, bgra }) => {
                assert_eq!((width, height), (ow, oh));
                assert_eq!(bgra.len(), (ow as usize) * (oh as usize) * 4);
            }
            // DXGI legitimately reports Unchanged on a static desktop.
            Ok(FrameSource::Unchanged) => assert_eq!(name, "dxgi"),
            Err(e) => panic!("capture failed: {e}"),
        }
        cap.set_target(640).unwrap();
        assert_eq!(cap.output_size(), fit_long_edge(sw, sh, 640));
    }
}
