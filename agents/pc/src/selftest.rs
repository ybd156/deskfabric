//! Real-hardware self-test (`rd-pc-agent selftest`).
//!
//! Exercises the same Win32 paths the agent uses at runtime: per-monitor DPI
//! awareness, GDI screen capture, JPEG encode + protocol frame build/validate,
//! and SendInput mouse/keyboard injection. Everything that could disturb the
//! user's desktop (clicks, wheel, typed text) is gated behind `--invasive`;
//! the default run only moves the cursor (and restores it) and taps VK_F24.

use std::time::{Duration, Instant};

use rd_protocol::frame::{build_frame, validate_frame};
use rd_protocol::input::PointerButton;
use serde_json::{json, Value};

use crate::capture::{self, fit_long_edge};
use crate::display;
use crate::dpi;
use crate::encode::encode_jpeg_bgra;
use crate::input::{InputBackend, InputExecutor, SendInputBackend};
use crate::timeutil::now_ms;

#[derive(Debug, Clone)]
pub struct SelftestOpts {
    /// Number of frames captured for the throughput measurement.
    pub frames: u32,
    pub long_edge: u16,
    pub quality: u8,
    /// Allow clicks / wheel / typed text (disturbs the focused window).
    pub invasive: bool,
}

impl Default for SelftestOpts {
    fn default() -> Self {
        SelftestOpts {
            frames: 30,
            long_edge: 960,
            quality: 65,
            invasive: false,
        }
    }
}

struct Check {
    name: &'static str,
    ok: bool,
    detail: String,
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn stats_ms(samples: &[f64]) -> Value {
    if samples.is_empty() {
        return json!({});
    }
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let sum: f64 = s.iter().sum();
    let avg = sum / s.len() as f64;
    json!({
        "n": s.len(),
        "avg_ms": round2(avg),
        "min_ms": round2(s[0]),
        "p50_ms": round2(pct(&s, 0.50)),
        "p95_ms": round2(pct(&s, 0.95)),
        "max_ms": round2(s[s.len() - 1]),
        "fps_from_avg": round2(if avg > 0.0 { 1000.0 / avg } else { 0.0 }),
    })
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Run the self-test, print a human report plus one `SELFTEST_JSON {...}` line.
/// Returns 0 when every mandatory check passed.
pub fn run_selftest(opts: &SelftestOpts) -> i32 {
    let mut checks: Vec<Check> = Vec::new();
    let mut report = serde_json::Map::new();

    // ---------- 1. DPI awareness ----------
    let dpi_status = dpi::enable_per_monitor_v2();
    let dpi_ok = dpi_status.per_monitor;
    checks.push(Check {
        name: "dpi_per_monitor_v2",
        ok: dpi_ok,
        detail: format!(
            "awareness={} per_monitor={} method={} last_error={}",
            dpi_status.awareness, dpi_status.per_monitor, dpi_status.method, dpi_status.last_error
        ),
    });
    report.insert(
        "dpi".into(),
        json!({
            "awareness": dpi_status.awareness,
            "per_monitor": dpi_status.per_monitor,
            "method": dpi_status.method,
            "last_error": dpi_status.last_error,
        }),
    );

    // ---------- 2. Screen metrics ----------
    let metrics = display::ScreenMetrics::current();
    let metrics_ok = metrics.primary_width > 0 && metrics.primary_height > 0;
    checks.push(Check {
        name: "display_metrics",
        ok: metrics_ok,
        detail: format!(
            "primary={}x{} virtual=({},{} {}x{})",
            metrics.primary_width,
            metrics.primary_height,
            metrics.virtual_left,
            metrics.virtual_top,
            metrics.virtual_width,
            metrics.virtual_height
        ),
    });
    report.insert(
        "display".into(),
        json!({
            "primary_width": metrics.primary_width,
            "primary_height": metrics.primary_height,
            "virtual_left": metrics.virtual_left,
            "virtual_top": metrics.virtual_top,
            "virtual_width": metrics.virtual_width,
            "virtual_height": metrics.virtual_height,
        }),
    );

    // ---------- 3. Capture + encode pipeline ----------
    let mut capture_stats = Value::Null;
    let mut encode_stats = Value::Null;
    let mut last_bgra: Option<(u32, u32, Vec<u8>)> = None;
    match capture::create_best(opts.long_edge) {
        Err(e) => {
            checks.push(Check {
                name: "capture_open",
                ok: false,
                detail: e,
            });
        }
        Ok((mut cap, fallback)) => {
            checks.push(Check {
                name: "capture_open",
                ok: true,
                detail: format!(
                    "backend={} source={}x{} output={}x{} max_fps={}{}",
                    cap.name(),
                    cap.source_size().0,
                    cap.source_size().1,
                    cap.output_size().0,
                    cap.output_size().1,
                    capture::max_fps_for(cap.name()),
                    fallback
                        .as_ref()
                        .map(|r| format!(" (gdi fallback: {r})"))
                        .unwrap_or_default()
                ),
            });
            // warm-up frame (first GDI capture can be slow)
            let _ = cap.capture();

            let mut capture_ms: Vec<f64> = Vec::new();
            let mut pipeline_ms: Vec<f64> = Vec::new();
            let mut frame_bytes: Vec<usize> = Vec::new();
            let mut frames_ok = 0u32;
            let mut frames_bad: Vec<String> = Vec::new();
            let mut dims = cap.output_size();
            let mut seq: u32 = 0;
            let mut unchanged = 0u32;
            let mut capture_errors = 0u32;

            for _ in 0..opts.frames.max(1) {
                let t0 = Instant::now();
                let src = match cap.capture() {
                    Ok(s) => s,
                    Err(e) => {
                        capture_errors += 1;
                        frames_bad.push(format!("capture: {e}"));
                        continue;
                    }
                };
                let t1 = Instant::now();
                let (w, h, bgra) = match src {
                    crate::capture::FrameSource::Fresh { width, height, bgra } => (width, height, bgra),
                    crate::capture::FrameSource::Unchanged => {
                        // DXGI reports Unchanged on a static desktop: not an error.
                        unchanged += 1;
                        std::thread::sleep(std::time::Duration::from_millis(16));
                        continue;
                    }
                };
                let jpeg = match encode_jpeg_bgra(&bgra, w, h, opts.quality) {
                    Ok(j) => j,
                    Err(e) => {
                        frames_bad.push(format!("encode: {e}"));
                        continue;
                    }
                };
                seq = seq.wrapping_add(1);
                let frame = build_frame(seq, now_ms(), w as u16, h as u16, &jpeg);
                let t2 = Instant::now();
                match validate_frame(&frame) {
                    Ok(hdr) => {
                        if hdr.jpeg_bytes as usize != jpeg.len() || frame.len() != 24 + jpeg.len() {
                            frames_bad.push("frame header length mismatch".into());
                        } else {
                            frames_ok += 1;
                        }
                    }
                    Err(e) => frames_bad.push(format!("validate_frame: {e}")),
                }
                capture_ms.push(t1.duration_since(t0).as_secs_f64() * 1000.0);
                pipeline_ms.push(t2.duration_since(t0).as_secs_f64() * 1000.0);
                frame_bytes.push(frame.len());
                dims = (w, h);
                last_bgra = Some((w, h, bgra));
            }

            let expected = fit_long_edge(
                metrics.primary_width,
                metrics.primary_height,
                opts.long_edge,
            );
            let dims_ok = dims == expected || dims == (metrics.primary_width, metrics.primary_height);
            let all_valid = (frames_ok as usize == capture_ms.len() && !capture_ms.is_empty())
                || (frames_ok == 0
                    && capture_ms.is_empty()
                    && capture_errors == 0
                    && unchanged > 0);
            checks.push(Check {
                name: "capture_frames",
                ok: all_valid,
                detail: format!(
                    "{frames_ok}/{} frames built+validated, unchanged_ticks={unchanged}, dims={}x{}, jpeg avg={} bytes",
                    capture_ms.len(),
                    dims.0,
                    dims.1,
                    frame_bytes.iter().sum::<usize>() / frame_bytes.len().max(1)
                ),
            });
            checks.push(Check {
                name: "capture_dims",
                ok: dims_ok,
                detail: format!(
                    "got {}x{}, expected fit_long_edge({})={}x{} or native {}x{}",
                    dims.0,
                    dims.1,
                    opts.long_edge,
                    expected.0,
                    expected.1,
                    metrics.primary_width,
                    metrics.primary_height
                ),
            });
            if !frames_bad.is_empty() {
                report.insert("frame_errors".into(), json!(frames_bad));
            }

            capture_stats = json!({
                "width": dims.0,
                "height": dims.1,
                "target_long_edge": opts.long_edge,
                "quality": opts.quality,
                "capture": stats_ms(&capture_ms),
                "pipeline_capture_encode_frame": stats_ms(&pipeline_ms),
                "jpeg_bytes_avg": frame_bytes.iter().sum::<usize>() / frame_bytes.len().max(1),
                "jpeg_bytes_min": frame_bytes.iter().min().copied().unwrap_or(0),
                "jpeg_bytes_max": frame_bytes.iter().max().copied().unwrap_or(0),
                "unchanged_ticks": unchanged,
                "backend": cap.name(),
                "max_fps": capture::max_fps_for(cap.name()),
            });

            // Encode-only timing on the last captured frame (5 runs, best-of).
            if let Some((w, h, bgra)) = &last_bgra {
                let mut enc: Vec<f64> = Vec::new();
                let mut enc_bytes = 0usize;
                for _ in 0..5 {
                    let t0 = Instant::now();
                    match encode_jpeg_bgra(bgra, *w, *h, opts.quality) {
                        Ok(j) => {
                            enc.push(t0.elapsed().as_secs_f64() * 1000.0);
                            enc_bytes = j.len();
                        }
                        Err(_) => break,
                    }
                }
                if !enc.is_empty() {
                    let best = enc.iter().cloned().fold(f64::INFINITY, f64::min);
                    encode_stats = json!({
                        "quality": opts.quality,
                        "width": w,
                        "height": h,
                        "jpeg_bytes": enc_bytes,
                        "best_ms": round2(best),
                        "runs_ms": enc.iter().map(|v| round2(*v)).collect::<Vec<_>>(),
                    });
                }
            }
        }
    }
    report.insert("capture".into(), capture_stats);
    report.insert("encode".into(), encode_stats);

    // ---------- 4. Input: coordinate mapping + SendInput ----------
    let mut backend = SendInputBackend::new(metrics);
    let executor = InputExecutor::new(metrics);

    // 4a. pure mapping sanity (no injection)
    let (cx, cy) = executor.target_px(0.5, 0.5);
    let map_ok = cx == (metrics.primary_width / 2) as i32
        && cy == (metrics.primary_height / 2) as i32
        && executor.target_px(0.0, 0.0) == (0, 0);
    checks.push(Check {
        name: "coord_mapping",
        ok: map_ok,
        detail: format!(
            "target_px(0.5,0.5)=({cx},{cy}) of {}x{}",
            metrics.primary_width, metrics.primary_height
        ),
    });

    // 4b. cursor move round-trip (restores the original position)
    let saved = display::cursor_pos();
    let left = metrics.virtual_left;
    let top = metrics.virtual_top;
    let w = metrics.virtual_width.max(1);
    let h = metrics.virtual_height.max(1);
    let p1 = (left + w / 4, top + h / 4);
    let p2 = (left + 3 * w / 4, top + 3 * h / 4);
    let (move_ok, move_detail, mv1, mv2) = (|| -> (bool, String, (i32, i32), (i32, i32)) {
        if let Err(e) = backend.mouse_move_abs(p1.0, p1.1) {
            return (false, format!("move1 failed: {e}"), (-1, -1), (-1, -1));
        }
        std::thread::sleep(Duration::from_millis(30));
        let mv1 = display::cursor_pos().unwrap_or((-1, -1));
        if let Err(e) = backend.mouse_move_abs(p2.0, p2.1) {
            return (false, format!("move2 failed: {e}"), mv1, (-1, -1));
        }
        std::thread::sleep(Duration::from_millis(30));
        let mv2 = display::cursor_pos().unwrap_or((-1, -1));
        let d1 = (mv1.0 - p1.0).abs().max((mv1.1 - p1.1).abs());
        let d2 = (mv2.0 - p2.0).abs().max((mv2.1 - p2.1).abs());
        (
            d1 <= 2 && d2 <= 2,
            format!(
                "target1=({},{}) got=({},{}) err={}px; target2=({},{}) got=({},{}) err={}px",
                p1.0, p1.1, mv1.0, mv1.1, d1, p2.0, p2.1, mv2.0, mv2.1, d2
            ),
            mv1,
            mv2,
        )
    })();
    if let Some((sx, sy)) = saved {
        let _ = display::set_cursor_pos(sx, sy);
    }
    checks.push(Check {
        name: "sendinput_mouse_move",
        ok: move_ok,
        detail: move_detail.clone(),
    });

    // 4c. key injection: VK_F24 (0x87) down/up — a key that is unassigned on
    // standard keyboards, so it cannot trigger any application shortcut.
    const VK_F24: u16 = 0x87;
    let key_res = backend
        .key_event(VK_F24, false, true)
        .and_then(|_| backend.key_event(VK_F24, false, false));
    let key_ok = key_res.is_ok();
    checks.push(Check {
        name: "sendinput_key",
        ok: key_ok,
        detail: match &key_res {
            Ok(()) => "VK_F24 down+up accepted by SendInput".into(),
            Err(e) => format!("VK_F24 failed: {e}"),
        },
    });

    // 4d. invasive actions (opt-in)
    let mut invasive = Value::Null;
    if opts.invasive {
        let click = backend
            .mouse_button(PointerButton::Left, true)
            .and_then(|_| backend.mouse_button(PointerButton::Left, false));
        std::thread::sleep(Duration::from_millis(50));
        let wheel = backend.mouse_wheel(1, 0).and_then(|_| backend.mouse_wheel(-1, 0));
        std::thread::sleep(Duration::from_millis(50));
        let text = backend.text_batch("rd");
        let inv_ok = click.is_ok() && wheel.is_ok() && text.is_ok();
        checks.push(Check {
            name: "sendinput_invasive",
            ok: inv_ok,
            detail: format!(
                "left click={:?} wheel(+1,-1)={:?} text(\"rd\")={:?}",
                click.as_ref().err(),
                wheel.as_ref().err(),
                text.as_ref().err()
            ),
        });
        invasive = json!({
            "click_ok": click.is_ok(),
            "wheel_ok": wheel.is_ok(),
            "text_ok": text.is_ok(),
        });
    }
    report.insert(
        "input".into(),
        json!({
            "backend": backend.name(),
            "mouse_move_ok": move_ok,
            "mouse_move_detail": move_detail,
            "move_p1": [mv1.0, mv1.1],
            "move_p2": [mv2.0, mv2.1],
            "key_f24_ok": key_ok,
            "invasive": invasive,
        }),
    );

    // ---------- 5. Report ----------
    let all_ok = checks.iter().all(|c| c.ok);
    println!("=== rd-pc-agent selftest ===");
    for c in &checks {
        println!(
            "[{}] {:<24} {}",
            if c.ok { "PASS" } else { "FAIL" },
            c.name,
            c.detail
        );
    }
    if let Some(c) = report.get("capture") {
        if !c.is_null() {
            println!(
                "capture: {}x{}  capture avg {} ms  pipeline avg {} ms  ~{} fps  jpeg avg {} B",
                c["width"], c["height"],
                c["capture"]["avg_ms"], c["pipeline_capture_encode_frame"]["avg_ms"],
                c["capture"]["fps_from_avg"], c["jpeg_bytes_avg"]
            );
        }
    }
    if let Some(e) = report.get("encode") {
        if !e.is_null() {
            println!(
                "encode: quality={} best {} ms  {} bytes",
                e["quality"], e["best_ms"], e["jpeg_bytes"]
            );
        }
    }
    if !opts.invasive {
        println!("note: invasive input actions (click/wheel/text) skipped; pass --invasive to test them");
    }
    let summary = json!({ "ok": all_ok, "checks": checks.iter().map(|c| json!({"name": c.name, "ok": c.ok, "detail": c.detail})).collect::<Vec<_>>(), "report": Value::Object(report) });
    println!("SELFTEST_JSON {}", serde_json::to_string(&summary).unwrap_or_else(|_| "{}".into()));

    if all_ok {
        0
    } else {
        1
    }
}
