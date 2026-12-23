//! Process DPI awareness (per-monitor v2) so GDI capture and SendInput absolute
//! coordinates both work in physical pixels on scaled displays.

use windows::Win32::Foundation::GetLastError;
use windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext, SetProcessDpiAwareness,
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    PROCESS_PER_MONITOR_DPI_AWARE,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpiStatus {
    /// `GetAwarenessFromDpiAwarenessContext` value: 0 unaware, 1 system, 2 per-monitor.
    pub awareness: u32,
    /// True when the process ended up per-monitor aware.
    pub per_monitor: bool,
    /// How the awareness was obtained: `already_set`, `set_context`, `set_process`, `failed`.
    pub method: &'static str,
    /// Win32 error code of the last failed attempt (0 when none).
    pub last_error: u32,
}

/// Must run before any window/GDI/input call. Safe to call multiple times.
pub fn enable_per_monitor_v2() -> DpiStatus {
    unsafe {
        let mut method = "already_set";
        let mut last_error = 0u32;

        match SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
            Ok(()) => {}
            Err(_) => {
                let err = GetLastError();
                // ERROR_ACCESS_DENIED (5) = awareness already set for this process.
                if err.0 != 5 {
                    last_error = err.0;
                    if SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE).is_ok() {
                        method = "set_process";
                    } else {
                        let err2 = GetLastError();
                        if err2.0 != 0 && err2.0 != 5 {
                            last_error = err2.0;
                        }
                        method = if err2.0 == 5 { "already_set" } else { "failed" };
                    }
                }
            }
        }
        if method == "already_set" && last_error != 0 {
            // The context call failed with a non-"already set" error and the fallback path
            // decided awareness was already configured; keep the recorded error for logs.
            method = "set_context";
        }

        let ctx = GetThreadDpiAwarenessContext();
        let awareness = GetAwarenessFromDpiAwarenessContext(ctx).0.max(0) as u32;
        DpiStatus {
            awareness,
            per_monitor: awareness == 2,
            method,
            last_error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_awareness_is_per_monitor() {
        let st = enable_per_monitor_v2();
        assert!(st.per_monitor, "expected per-monitor aware, got {st:?}");
        assert_eq!(st.awareness, 2);
        // Second call must be a harmless no-op.
        let again = enable_per_monitor_v2();
        assert!(again.per_monitor);
    }
}
