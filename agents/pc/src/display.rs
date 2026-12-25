//! Screen metrics and coordinate mapping between protocol-normalised coordinates and
//! physical screen pixels / SendInput absolute units.

use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetCursorPos, GetSystemMetrics, LoadCursorW, CURSORINFO, HCURSOR, IDC_APPSTARTING,
    IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// Physical-pixel screen metrics (valid after per-monitor-v2 DPI awareness).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenMetrics {
    pub virtual_left: i32,
    pub virtual_top: i32,
    pub virtual_width: i32,
    pub virtual_height: i32,
    /// Primary monitor size in physical pixels (capture region and normalised space).
    pub primary_width: u32,
    pub primary_height: u32,
}

impl ScreenMetrics {
    pub fn current() -> ScreenMetrics {
        unsafe {
            let virtual_left = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let virtual_top = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let virtual_width = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let virtual_height = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            let primary_width = GetSystemMetrics(SM_CXSCREEN).max(1) as u32;
            let primary_height = GetSystemMetrics(SM_CYSCREEN).max(1) as u32;
            ScreenMetrics {
                virtual_left,
                virtual_top,
                virtual_width,
                virtual_height,
                primary_width,
                primary_height,
            }
        }
    }

    /// Test helper: single monitor with origin (0,0).
    pub fn fake(width: u32, height: u32) -> ScreenMetrics {
        ScreenMetrics {
            virtual_left: 0,
            virtual_top: 0,
            virtual_width: width.max(1) as i32,
            virtual_height: height.max(1) as i32,
            primary_width: width.max(1),
            primary_height: height.max(1),
        }
    }
}

/// Protocol normalised coordinate `[0,1]` → pixel inside the capture region.
/// `px = floor(x * width)`, clamped to `[0, width-1]`. Non-finite → 0.
pub fn normalize_to_px(nx: f64, ny: f64, width: u32, height: u32) -> (i32, i32) {
    let w = width.max(1) as f64;
    let h = height.max(1) as f64;
    let fx = if nx.is_finite() { (nx * w).floor() } else { 0.0 };
    let fy = if ny.is_finite() { (ny * h).floor() } else { 0.0 };
    let px = fx.clamp(0.0, (width.max(1) - 1) as f64) as i32;
    let py = fy.clamp(0.0, (height.max(1) - 1) as f64) as i32;
    (px, py)
}

/// Physical pixel (virtual-desktop coordinates) → SendInput absolute 0..65535 units.
pub fn to_absolute(px: i32, py: i32, m: &ScreenMetrics) -> (i32, i32) {
    let denom_x = (m.virtual_width.max(2) - 1) as f64;
    let denom_y = (m.virtual_height.max(2) - 1) as f64;
    let ax = (((px - m.virtual_left) as f64) * 65535.0 / denom_x)
        .round()
        .clamp(0.0, 65535.0) as i32;
    let ay = (((py - m.virtual_top) as f64) * 65535.0 / denom_y)
        .round()
        .clamp(0.0, 65535.0) as i32;
    (ax, ay)
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok().map(|_| (p.x, p.y)) }
}

pub fn set_cursor_pos(x: i32, y: i32) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::SetCursorPos(x, y).is_ok() }
}

/// Live cursor state pushed to the controller as `cursor.state` so the remote
/// view can draw a pointer overlay (the screen capture itself has no cursor).
#[derive(Clone, Debug, PartialEq)]
pub struct CursorState {
    /// Normalised position over the captured (primary) monitor, 0..1.
    pub x: f64,
    pub y: f64,
    pub visible: bool,
    /// CSS cursor keyword hint: arrow | ibeam | hand | wait | crosshair | ...
    pub shape: &'static str,
}

fn standard_cursors() -> &'static [(usize, &'static str)] {
    use std::sync::OnceLock;
    static CUR: OnceLock<Vec<(usize, &'static str)>> = OnceLock::new();
    CUR.get_or_init(|| {
        let ids: [(windows::core::PCWSTR, &'static str); 12] = [
            (IDC_ARROW, "arrow"),
            (IDC_IBEAM, "ibeam"),
            (IDC_HAND, "hand"),
            (IDC_WAIT, "wait"),
            (IDC_APPSTARTING, "progress"),
            (IDC_CROSS, "crosshair"),
            (IDC_SIZENS, "ns-resize"),
            (IDC_SIZEWE, "ew-resize"),
            (IDC_SIZENWSE, "nwse-resize"),
            (IDC_SIZENESW, "nesw-resize"),
            (IDC_SIZEALL, "move"),
            (IDC_NO, "not-allowed"),
        ];
        let mut out = Vec::with_capacity(ids.len() + 1);
        for (id, name) in ids {
            if let Ok(h) = unsafe { LoadCursorW(None, id) } {
                out.push((h.0 as usize, name));
            }
        }
        if let Ok(h) = unsafe { LoadCursorW(None, IDC_HELP) } {
            out.push((h.0 as usize, "help"));
        }
        out
    })
}

/// Sample the real pointer: normalised primary-monitor position, visibility and
/// a cursor shape hint. Returns visible=false when the cursor is hidden or the
/// Win32 call fails.
pub fn cursor_state(metrics: &ScreenMetrics) -> CursorState {
    let mut info = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetCursorInfo(&mut info).is_ok() };
    if !ok {
        return CursorState { x: 0.0, y: 0.0, visible: false, shape: "arrow" };
    }
    let visible = (info.flags.0 & 1) != 0 && !info.hCursor.is_invalid();
    let w = metrics.primary_width.max(1) as f64;
    let h = metrics.primary_height.max(1) as f64;
    let x = ((info.ptScreenPos.x as f64) / w).clamp(0.0, 1.0);
    let y = ((info.ptScreenPos.y as f64) / h).clamp(0.0, 1.0);
    let mut shape = "arrow";
    let cur_handle = info.hCursor.0 as usize;
    for (hcur, name) in standard_cursors() {
        if *hcur == cur_handle {
            shape = *name;
            break;
        }
    }
    CursorState { x, y, visible, shape }
}

/// Keeps the system and the display awake while the host is running, so a
/// remote session is not interrupted by the machine going to sleep or the
/// display blanking (which would make desktop capture unavailable). Runs on
/// its own thread because `SetThreadExecutionState` is per-thread; dropping
/// the guard restores the default behaviour.
pub struct AwakeGuard {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AwakeGuard {
    pub fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("rd-awake".into())
            .spawn(move || {
                #[cfg(windows)]
                unsafe {
                    // ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
                    SetThreadExecutionState(0x8000_0000 | 0x0000_0001 | 0x0000_0002);
                }
                // Block until the guard is dropped (sender disconnected).
                let _ = rx.recv();
                #[cfg(windows)]
                unsafe {
                    // ES_CONTINUOUS: clear the requirements set above.
                    SetThreadExecutionState(0x8000_0000);
                }
            })
            .ok();
        AwakeGuard {
            stop: Some(tx),
            thread,
        }
    }
}

impl Default for AwakeGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AwakeGuard {
    fn drop(&mut self) {
        // Dropping the sender makes the worker's `recv()` return.
        self.stop.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(windows)]
extern "system" {
    fn SetThreadExecutionState(flags: u32) -> u32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_floor_and_clamp() {
        assert_eq!(normalize_to_px(0.0, 0.0, 960, 540), (0, 0));
        assert_eq!(normalize_to_px(0.5, 0.5, 960, 540), (480, 270));
        assert_eq!(normalize_to_px(1.0, 1.0, 960, 540), (959, 539));
        assert_eq!(normalize_to_px(-0.5, 2.0, 960, 540), (0, 539));
        assert_eq!(normalize_to_px(f64::NAN, f64::INFINITY, 960, 540), (0, 0));
        assert_eq!(normalize_to_px(0.9999, 0.0001, 1, 1), (0, 0));
    }

    #[test]
    fn absolute_units_cover_virtual_desktop() {
        let m = ScreenMetrics {
            virtual_left: -1920,
            virtual_top: -200,
            virtual_width: 4480,
            virtual_height: 1800,
            primary_width: 2560,
            primary_height: 1600,
        };
        assert_eq!(to_absolute(-1920, -200, &m), (0, 0));
        assert_eq!(to_absolute(2559, 1599, &m), (65535, 65535));
        // Primary origin maps to a quarter-ish of the virtual desktop.
        let (ax, _) = to_absolute(0, 0, &m);
        assert!((ax as f64 - 1920.0 * 65535.0 / 4479.0).abs() <= 1.0);
        // Out-of-range pixels are clamped.
        assert_eq!(to_absolute(-99999, 99999, &m), (0, 65535));
        // Fake single monitor: 0 → 0, last pixel → 65535.
        let f = ScreenMetrics::fake(1920, 1080);
        assert_eq!(to_absolute(0, 0, &f), (0, 0));
        assert_eq!(to_absolute(1919, 1079, &f), (65535, 65535));
    }

    #[test]
    fn current_metrics_are_sane() {
        let _ = crate::dpi::enable_per_monitor_v2();
        let m = ScreenMetrics::current();
        assert!(m.primary_width >= 320 && m.primary_height >= 200, "{m:?}");
        assert!(m.virtual_width >= m.primary_width as i32, "{m:?}");
        assert!(m.virtual_height >= m.primary_height as i32, "{m:?}");
    }
}
