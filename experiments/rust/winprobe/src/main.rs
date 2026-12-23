//! t14 probe: does the Windows capture/input crate set compile, and do the
//! APIs we need for the PC Agent actually work at runtime?
//!
//! What runs:
//!   * `windows` crate: GetSystemMetrics + GetCursorPos (read-only queries).
//!   * `xcap` 0.11: enumerate monitors + capture one RGBA frame (GDI/WGC path).
//!   * `enigo` 0.6: create the input injector and query display/cursor.
//!     Input injection APIs are compiled but deliberately NOT executed here.
//!   * `scrap` 0.5: DXGI Desktop Duplication capture (BGRA frame bytes).
//!
//! Nothing is written to disk and no input is injected — the probe only reports
//! sizes, timings and error strings so the spike stays side-effect free.

use std::time::Instant;

use enigo::{Direction, Enigo, Key, Keyboard, Mouse, Settings};

/// Optional: `winprobe dpi` opts the process into Per-Monitor-V2 DPI awareness
/// before any query, so we can compare physical vs virtualized coordinates.
fn maybe_set_dpi_awareness() {
    if !std::env::args().any(|a| a == "dpi") {
        return;
    }
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    let ok = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    println!("[dpi] SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) ok={}", ok.is_ok());
}

fn main() {
    println!("== winprobe (t14) ==");
    maybe_set_dpi_awareness();
    probe_windows_crate();
    probe_xcap();
    probe_enigo();
    probe_scrap();
    println!("== winprobe done ==");
}

/// `windows` crate: raw Win32 queries + compile-only SendInput reference.
fn probe_windows_crate() {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
    };

    #[allow(dead_code)]
    fn send_input_compiles() {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: 0x41,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // Never called: only proves the SendInput signature type-checks.
        let _ = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    }

    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let mut pt = POINT::default();
    let cursor = unsafe { GetCursorPos(&mut pt) };
    println!(
        "[windows 0.101] screen={w}x{h} cursor_pos=({},{}) GetCursorPos_ok={}",
        pt.x,
        pt.y,
        cursor.is_ok()
    );
}

/// `xcap` 0.11: monitor enumeration + single-frame RGBA capture.
fn probe_xcap() {
    let t_all = Instant::now();
    match xcap::Monitor::all() {
        Ok(monitors) => {
            println!(
                "[xcap 0.11] Monitor::all -> {} monitor(s) in {:.2} ms",
                monitors.len(),
                t_all.elapsed().as_secs_f64() * 1e3
            );
            for (i, m) in monitors.iter().enumerate() {
                let name = m.name().unwrap_or_default();
                let (w, h) = (m.width().unwrap_or(0), m.height().unwrap_or(0));
                let scale = m.scale_factor().unwrap_or(0.0);
                let primary = m.is_primary().unwrap_or(false);
                let t_cap = Instant::now();
                match m.capture_image() {
                    Ok(img) => {
                        let cap_ms = t_cap.elapsed().as_secs_f64() * 1e3;
                        println!(
                            "[xcap 0.11]   #{i} name={name:?} {w}x{h} scale={scale} primary={primary} \
                             capture_image -> {}x{} rgba_bytes={} in {:.2} ms",
                            img.width(),
                            img.height(),
                            img.as_raw().len(),
                            cap_ms
                        );
                        // Warm loop: steady-state cost without first-call init.
                        let mut warm = Vec::new();
                        for _ in 0..4 {
                            let t = Instant::now();
                            match m.capture_image() {
                                Ok(_) => warm.push(format!("{:.1}", t.elapsed().as_secs_f64() * 1e3)),
                                Err(e) => {
                                    warm.push(format!("ERR:{e:?}"));
                                    break;
                                }
                            }
                        }
                        println!("[xcap 0.11]   #{i} warm capture ms: {}", warm.join(", "));
                    }
                    Err(e) => {
                        println!("[xcap 0.11]   #{i} name={name:?} {w}x{h} capture_image ERR: {e:?}")
                    }
                }
            }
        }
        Err(e) => println!("[xcap 0.11] Monitor::all ERR: {e:?}"),
    }
}

/// `enigo` 0.6: constructor + read-only queries; injection only compile-checked.
fn probe_enigo() {
    #[allow(dead_code)]
    fn input_api_compiles(enigo: &mut Enigo) {
        // Never called from main: proves the input API types line up without
        // moving the user's mouse or typing into their desktop.
        let _ = enigo.move_mouse(10, 10, enigo::Coordinate::Abs);
        let _ = enigo.key(Key::Shift, Direction::Click);
        let _ = enigo.button(enigo::Button::Left, Direction::Click);
        let _ = enigo.text("hello");
    }

    match Enigo::new(&Settings::default()) {
        Ok(enigo) => {
            let display = enigo.main_display();
            let location = enigo.location();
            println!("[enigo 0.6] Enigo::new ok; main_display={display:?} location={location:?}");
        }
        Err(e) => println!("[enigo 0.6] Enigo::new ERR: {e:?}"),
    }
}

/// `scrap` 0.5: DXGI Desktop Duplication single-frame capture.
///
/// Note: the public facade (`scrap::Display` / `scrap::Capturer`) wraps the
/// raw DXGI capturer; `Capturer::frame()` uses a 0 ms acquire timeout, so a
/// freshly created capturer can legitimately return `WouldBlock` on the first
/// call — we retry briefly.
fn probe_scrap() {
    match scrap::Display::all() {
        Ok(displays) => {
            println!("[scrap 0.5] Display::all -> {} display(s)", displays.len());
            for (i, display) in displays.into_iter().take(2).enumerate() {
                let (w, h) = (display.width(), display.height());
                let t = Instant::now();
                match scrap::Capturer::new(display) {
                    Ok(mut cap) => {
                        let mut last_err = None;
                        let mut got_frame = false;
                        for attempt in 0..10 {
                            match cap.frame() {
                                Ok(frame) => {
                                    let ms = t.elapsed().as_secs_f64() * 1e3;
                                    println!(
                                        "[scrap 0.5] display#{i} {w}x{h} frame ok on attempt {attempt}: \
                                         {} bytes (bgra) in {:.2} ms ({:.1} MiB/s)",
                                        frame.len(),
                                        ms,
                                        (frame.len() as f64 / (1024.0 * 1024.0))
                                            / (ms / 1e3).max(1e-9)
                                    );
                                    last_err = None;
                                    got_frame = true;
                                    break;
                                }
                                Err(e) => {
                                    last_err = Some(e);
                                    std::thread::sleep(std::time::Duration::from_millis(10));
                                }
                            }
                        }
                        if let Some(e) = last_err {
                            let ms = t.elapsed().as_secs_f64() * 1e3;
                            println!(
                                "[scrap 0.5] display#{i} {w}x{h} frame ERR after 10 tries ({:.0} ms): {e}",
                                ms
                            );
                        }
                        if got_frame {
                            // Desktop Duplication only produces a frame when the
                            // desktop changes; probe() is a 0 ms acquire, so a
                            // static desktop is expected to yield WouldBlock.
                            let (mut ok_n, mut would_block, mut other) = (0u32, 0u32, 0u32);
                            let t2 = Instant::now();
                            for _ in 0..10 {
                                match cap.frame() {
                                    Ok(_) => ok_n += 1,
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => would_block += 1,
                                    Err(_) => other += 1,
                                }
                            }
                            println!(
                                "[scrap 0.5] display#{i} next 10 immediate frame() calls on a static desktop: \
                                 ok={ok_n} would_block={would_block} other={other} in {:.1} ms",
                                t2.elapsed().as_secs_f64() * 1e3
                            );
                        }
                    }
                    Err(e) => println!("[scrap 0.5] display#{i} Capturer::new ERR: {e}"),
                }
            }
        }
        Err(e) => println!("[scrap 0.5] Display::all ERR: {e}"),
    }
}
