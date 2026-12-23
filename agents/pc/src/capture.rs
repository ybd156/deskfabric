//! Screen capture backends. Production path: GDI (`GetDC(NULL)` → `BitBlt`/`StretchBlt`
//! into a top-down 32-bit DIB section, then copied into a BGRA `Vec<u8>`).
//!
//! The DXGI (`scrap`) fallback explored in the t4/t14 spikes is intentionally not wired:
//! its static-screen `WouldBlock` polling loop and COM threading add risk without
//! improving the 12–15 fps MVP budget (GDI: 57.7 ms full-res BitBlt, 18.8 fps balanced
//! StretchBlt HALFTONE — see docs/spikes/pc.md).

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
}
