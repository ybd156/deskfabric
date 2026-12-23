"""Benchmark screen capture and encoding paths for the PC Agent spike.

Measures on the real console session:
  1. Pillow ImageGrab.grab() full screen, per-frame latency (ms) and FPS
  2. Pillow ImageGrab per-monitor bbox + all_screens=True
  3. Raw GDI BitBlt capture via ctypes (lower bound for a Rust `windows` impl)
  4. JPEG encode time / size / PSNR at several qualities
  5. PNG / WebP encode time + size for comparison
  6. Downscale (1280x800) + JPEG encode
  7. Realistic pipeline: GDI capture -> BGRA->RGB -> JPEG q75 (and the Pillow
     ImageGrab -> JPEG q75 variant)
  8. Frame-to-frame churn (changed pixel ratio + dirty bbox) for delta ideas

Usage:
    python bench_capture.py [--frames 60] [--warmup 5] [--out-dir DIR]
"""
from __future__ import annotations

import argparse
import io
import json
import math
import sys
import time
from pathlib import Path

import numpy as np
from PIL import Image, ImageGrab, features

import common
from common import stats, utc_now
from gdi_capture import CAPTUREBLT, SRCCOPY, GdiScreenCapture


def timed(fn, iterations: int, warmup: int = 0) -> tuple[list[float], object]:
    """Run fn `warmup + iterations` times; return (ms list, last result)."""
    last = None
    for _ in range(max(0, warmup)):
        last = fn()
    out: list[float] = []
    for _ in range(iterations):
        t0 = time.perf_counter()
        last = fn()
        out.append((time.perf_counter() - t0) * 1000.0)
    return out, last


def psnr(a: np.ndarray, b: np.ndarray) -> float:
    mse = float(np.mean((a.astype(np.float32) - b.astype(np.float32)) ** 2))
    if mse <= 1e-9:
        return 99.0
    return round(10.0 * math.log10(255.0 * 255.0 / mse), 2)


def encode_jpeg(img: Image.Image, quality: int) -> bytes:
    buf = io.BytesIO()
    img.save(buf, format="JPEG", quality=quality, optimize=False, subsampling=2)
    return buf.getvalue()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frames", type=int, default=60)
    parser.add_argument("--warmup", type=int, default=5)
    parser.add_argument("--out-dir", default=str(common.RESULTS_DIR))
    args = parser.parse_args()
    common.ensure_utf8_stdio()

    common.enable_dpi_awareness()
    vs = common.virtual_screen_rect()
    w, h = vs["width"], vs["height"]
    left, top = vs["left"], vs["top"]
    result: dict = {
        "screen": {"width": w, "height": h, "left": left, "top": top,
                   "monitors": common.enumerate_monitors()},
        "frames": args.frames,
        "warmup": args.warmup,
    }
    print(f"screen: {w}x{h} @({left},{top})  frames={args.frames}")

    # --- 1. Pillow ImageGrab full screen --------------------------------
    ms, _ = timed(lambda: ImageGrab.grab(), args.frames, args.warmup)
    result["imagegrab_full"] = {
        "ms": stats(ms), "fps_at_mean": round(1000.0 / (sum(ms) / len(ms)), 1),
    }
    print("1. ImageGrab full:", json.dumps(result["imagegrab_full"]))

    # --- 2. ImageGrab per monitor bbox + all_screens --------------------
    mon = result["screen"]["monitors"][0]["rect"] if result["screen"]["monitors"] else [left, top, w, h]
    bbox = (mon[0], mon[1], mon[0] + mon[2], mon[1] + mon[3])
    ms, _ = timed(lambda: ImageGrab.grab(bbox=bbox), max(10, args.frames // 2), 3)
    result["imagegrab_bbox_monitor"] = {"bbox": list(bbox), "ms": stats(ms)}
    ms, _ = timed(lambda: ImageGrab.grab(all_screens=True), max(10, args.frames // 2), 3)
    result["imagegrab_all_screens"] = {"ms": stats(ms)}
    print("2. ImageGrab bbox:", result["imagegrab_bbox_monitor"]["ms"]["mean"], "ms;",
          "all_screens:", result["imagegrab_all_screens"]["ms"]["mean"], "ms")

    # --- 3. Raw GDI BitBlt ------------------------------------------------
    gdi = GdiScreenCapture(left, top, w, h)
    ms, _ = timed(gdi.capture, args.frames, args.warmup)
    result["gdi_bitblt_raw"] = {
        "ms": stats(ms), "fps_at_mean": round(1000.0 / (sum(ms) / len(ms)), 1),
        "bytes_per_frame": w * h * 4,
    }
    print("3. GDI BitBlt raw:", json.dumps(result["gdi_bitblt_raw"]["ms"]),
          f"fps={result['gdi_bitblt_raw']['fps_at_mean']}")

    # Cross-check GDI output against ImageGrab pixels (same moment).
    raw = gdi.capture()
    img_gdi = Image.frombuffer("RGB", (w, h), raw, "raw", "BGRX", 0, 1)
    img_grab = ImageGrab.grab()
    a = np.asarray(img_gdi, dtype=np.int16)
    b = np.asarray(img_grab.convert("RGB"), dtype=np.int16)
    diff = np.abs(a - b)
    result["gdi_vs_imagegrab_parity"] = {
        "imagegrab_size": list(img_grab.size),
        "gdi_size": [w, h],
        "mean_abs_diff": round(float(diff.mean()), 4),
        "pixels_diff_gt_8_ratio": round(float((diff.max(axis=2) > 8).mean()), 6),
    }
    print("   GDI vs ImageGrab parity:", json.dumps(result["gdi_vs_imagegrab_parity"]))

    # --- 3b. CAPTUREBLT cost, and sub-region BitBlt cost -------------------
    with GdiScreenCapture(left, top, w, h, flags=SRCCOPY) as gdi_plain:
        ms_plain, _ = timed(gdi_plain.capture, 30, 3)
    result["gdi_bitblt_srccopy_only"] = {"ms": stats(ms_plain)}
    region_rows = []
    for rw, rh in ((1280, 800), (640, 400), (256, 256)):
        ms_r, _ = timed(lambda rw=rw, rh=rh: gdi.capture_region(0, 0, rw, rh), 20, 2)
        region_rows.append({"region": [rw, rh],
                            "ms": stats(ms_r),
                            "bytes": rw * rh * 4})
    result["gdi_bitblt_regions"] = region_rows
    print("3b. bitblt SRCCOPY only:", result["gdi_bitblt_srccopy_only"]["ms"]["mean"],
          "ms; regions:", [(r["region"], r["ms"]["mean"]) for r in region_rows])

    # --- 4/5/6. Encode benchmarks on a fixed frame ------------------------
    base = img_grab.convert("RGB")
    base_arr = np.asarray(base)

    jpeg_results = []
    for q in (40, 60, 75, 85, 92):
        ms, data = timed(lambda q=q: encode_jpeg(base, q), 15, 2)
        img_rec = Image.open(io.BytesIO(data)).convert("RGB")
        jpeg_results.append({
            "quality": q,
            "encode_ms": stats(ms),
            "bytes": len(data),
            "kib": round(len(data) / 1024.0, 1),
            "bpp": round(len(data) * 8.0 / (w * h), 3),
            "psnr_db": psnr(base_arr, np.asarray(img_rec)),
        })
    result["jpeg_encode"] = jpeg_results
    print("4. JPEG:", [(r["quality"], r["encode_ms"]["mean"], r["kib"], r["psnr_db"]) for r in jpeg_results])

    png_results = []
    for level in (1, 3, 6):
        def _png(level=level):
            buf = io.BytesIO()
            base.save(buf, format="PNG", compress_level=level)
            return buf.getvalue()
        ms, data = timed(_png, 5, 1)
        png_results.append({"compress_level": level, "encode_ms": stats(ms),
                            "bytes": len(data), "kib": round(len(data) / 1024.0, 1)})
    result["png_encode"] = png_results
    print("5. PNG:", [(r["compress_level"], r["encode_ms"]["mean"], r["kib"]) for r in png_results])

    if features.check("webp"):
        webp_results = []
        for q, method in ((75, 0), (75, 4), (90, 0)):
            def _webp(q=q, method=method):
                buf = io.BytesIO()
                base.save(buf, format="WEBP", quality=q, method=method)
                return buf.getvalue()
            ms, data = timed(_webp, 5, 1)
            webp_results.append({"quality": q, "method": method, "encode_ms": stats(ms),
                                 "bytes": len(data), "kib": round(len(data) / 1024.0, 1)})
        result["webp_encode"] = webp_results
        print("   WebP:", [(r["quality"], r["method"], r["encode_ms"]["mean"], r["kib"]) for r in webp_results])
    else:
        result["webp_encode"] = None

    # Downscale to common desktop sizes, then JPEG q75.
    scaled = []
    for (sw, sh) in ((1920, 1200), (1280, 800), (1024, 640)):
        def _scale_jpeg(sw=sw, sh=sh):
            small = base.resize((sw, sh), Image.Resampling.BILINEAR)
            return encode_jpeg(small, 75)
        ms, data = timed(_scale_jpeg, 10, 2)
        scaled.append({"size": [sw, sh], "ms": stats(ms), "kib": round(len(data) / 1024.0, 1),
                       "bpp_vs_original": round(len(data) * 8.0 / (w * h), 3)})
    result["downscale_jpeg_q75"] = scaled
    print("6. downscale+JPEG75:", [(s["size"], s["ms"]["mean"], s["kib"]) for s in scaled])

    # --- 7. Realistic pipelines -------------------------------------------
    def pipe_gdi_jpeg():
        raw_ = gdi.capture()
        im = Image.frombuffer("RGB", (w, h), raw_, "raw", "BGRX", 0, 1)
        return encode_jpeg(im, 75)

    def pipe_grab_jpeg():
        im = ImageGrab.grab()
        if im.size != (w, h):
            im = im.resize((w, h))
        return encode_jpeg(im.convert("RGB"), 75)

    ms_gdi, data_gdi = timed(pipe_gdi_jpeg, 30, 3)
    ms_grab, data_grab = timed(pipe_grab_jpeg, 30, 3)
    result["pipeline"] = {
        "gdi_to_jpeg_q75": {"ms": stats(ms_gdi), "kib": round(len(data_gdi) / 1024.0, 1),
                            "fps_at_mean": round(1000.0 / (sum(ms_gdi) / len(ms_gdi)), 1)},
        "imagegrab_to_jpeg_q75": {"ms": stats(ms_grab), "kib": round(len(data_grab) / 1024.0, 1),
                                  "fps_at_mean": round(1000.0 / (sum(ms_grab) / len(ms_grab)), 1)},
    }
    print("7. pipeline:", json.dumps(result["pipeline"]))

    # --- 8. Frame churn (delta encoding potential) ------------------------
    raw1 = gdi.capture()
    f1 = Image.frombuffer("RGB", (w, h), raw1, "raw", "BGRX", 0, 1).copy()
    time.sleep(0.3)
    raw2 = gdi.capture()
    f2 = Image.frombuffer("RGB", (w, h), raw2, "raw", "BGRX", 0, 1).copy()
    d = np.abs(np.asarray(f1, dtype=np.int16) - np.asarray(f2, dtype=np.int16)).max(axis=2)
    changed = d > 8
    ratio = float(changed.mean())
    ys, xs = np.nonzero(changed)
    bbox_changed = None
    if len(xs):
        bbox_changed = [int(xs.min()), int(ys.min()), int(xs.max() - xs.min() + 1), int(ys.max() - ys.min() + 1)]
    result["frame_churn_300ms"] = {
        "changed_pixel_ratio_gt8": round(ratio, 6),
        "changed_bbox": bbox_changed,
    }
    print("8. churn over 300ms:", result["frame_churn_300ms"])

    gdi.close()

    path = common.save_result("capture_bench", result, out_dir=Path(args.out_dir))
    print(f"\n[saved] {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
