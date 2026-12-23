"""Protocol preset pipeline benchmark (PROTOCOL §9): capture -> resize -> JPEG -> frame.

For each frozen preset (low / balanced / high) this measures on the PRIMARY
monitor, end to end, using the same primitives a production agent would use:

  1. GDI BitBlt of the full primary monitor            (gdi_capture.GdiScreenCapture)
  2. resize so the long edge == preset long_edge       (Pillow, short edge = floor(aspect), no upscale)
  3. JPEG encode at preset quality                     (Pillow/libjpeg-turbo, 4:2:0)
  4. frame = 24-byte PROTOCOL v1.1 header + JPEG       (frame_header.build_frame, validated)

It answers: can this machine sustain the frozen presets (low 640/55/8fps,
balanced 960/65/12fps, high 1280/72/15fps) and which adaptive stepdown fires?

Extras:
  * resize filter trade-off at balanced (NEAREST..LANCZOS, speed vs PSNR)
  * experimental GDI StretchBlt direct capture+downscale (HALFTONE / COLORONCOLOR)
  * Pillow ImageGrab reference pipeline for balanced

Run:  python experiments/pc/bench_presets.py [--samples 12]
Out:  experiments/pc/results/preset_bench.json
"""
from __future__ import annotations

import argparse
import ctypes
import io
import json
import sys
import time
from pathlib import Path

import numpy as np
from PIL import Image, ImageGrab

sys.path.insert(0, str(Path(__file__).resolve().parent))
import common  # noqa: E402
import frame_header  # noqa: E402
from gdi_capture import COLORONCOLOR, HALFTONE, GdiScreenCapture, GdiStretchCapture  # noqa: E402

# PROTOCOL §9 frozen presets (long_edge, quality, fps)
PRESETS = {
    "low": {"long_edge": 640, "quality": 55, "fps": 8},
    "balanced": {"long_edge": 960, "quality": 65, "fps": 12},
    "high": {"long_edge": 1280, "quality": 72, "fps": 15},
}
JPEG_SUBSAMPLING = 2  # 4:2:0


def fit_dims(w: int, h: int, long_edge: int) -> tuple[int, int]:
    """PROTOCOL §9: scale short edge by aspect (floor, min 1); never upscale."""
    if max(w, h) <= long_edge:
        return w, h
    if w >= h:
        return long_edge, max(1, int(h * long_edge / w))
    return max(1, int(w * long_edge / h)), long_edge


def encode_jpeg(img: Image.Image, quality: int) -> bytes:
    buf = io.BytesIO()
    img.save(buf, format="JPEG", quality=quality, optimize=False, subsampling=JPEG_SUBSAMPLING)
    return buf.getvalue()


def psnr(a: np.ndarray, b: np.ndarray) -> float:
    mse = float(np.mean((a.astype(np.float32) - b.astype(np.float32)) ** 2))
    if mse <= 1e-12:
        return 99.0
    return float(10.0 * np.log10(255.0 * 255.0 / mse))


def _from_bgra(buf_or_bytes, w: int, h: int) -> Image.Image:
    """Zero-copy view of a 32bpp BGRA buffer as RGB (valid until buffer is refilled)."""
    return Image.frombuffer("RGB", (w, h), buf_or_bytes, "raw", "BGRX", 0, 1)


def bench_preset(cap: GdiScreenCapture, buf: ctypes.Array, left: int, top: int,
                 sw: int, sh: int, name: str, cfg: dict, samples: int, warmup: int) -> tuple[dict, Image.Image]:
    tw, th = fit_dims(sw, sh, cfg["long_edge"])
    q = cfg["quality"]
    rows: list[dict] = []
    last_small: Image.Image | None = None
    last_jpeg: bytes = b""
    seq = 0
    for i in range(warmup + samples):
        t0 = time.perf_counter()
        cap.capture_into(buf)
        t1 = time.perf_counter()
        full = _from_bgra(buf, sw, sh)
        small = full.resize((tw, th), Image.Resampling.BILINEAR) if (tw, th) != (sw, sh) else full.copy()
        t2 = time.perf_counter()
        jpeg = encode_jpeg(small, q)
        t3 = time.perf_counter()
        if i >= warmup:
            seq += 1
            rows.append({"cap_ms": (t1 - t0) * 1e3, "conv_resize_ms": (t2 - t1) * 1e3,
                         "encode_ms": (t3 - t2) * 1e3, "total_ms": (t3 - t0) * 1e3,
                         "jpeg_bytes": len(jpeg)})
            last_small, last_jpeg = small, jpeg
    assert last_small is not None

    # Frame building against the v1.1 header (u32 jpeg_bytes, no reserved)
    ts_ms = int(time.time() * 1000)
    frame_ok, frame_code, frame_why = True, None, None
    try:
        frame = frame_header.build_frame(seq, ts_ms, tw, th, last_jpeg)
        ok, frame_code, frame_why = frame_header.validate_frame(frame)
        frame_ok = bool(ok)
        header_hex = frame[:24].hex().upper()
        frame_len = len(frame)
    except frame_header.FrameError as exc:  # oversize JPEG for the frozen wire limit
        frame_ok = False
        frame_code = exc.code
        frame_why = str(exc)
        header_hex = frame_header.encode_header(seq, ts_ms, tw, th,
                                                min(len(last_jpeg), frame_header.MAX_JPEG_BYTES)).hex().upper()
        frame_len = 24 + len(last_jpeg)

    cap_ms = [r["cap_ms"] for r in rows]
    conv_ms = [r["conv_resize_ms"] for r in rows]
    enc_ms = [r["encode_ms"] for r in rows]
    tot_ms = [r["total_ms"] for r in rows]
    sizes = [r["jpeg_bytes"] for r in rows]
    mean_total = float(np.mean(tot_ms))
    fps_at_mean = 1000.0 / mean_total if mean_total > 0 else 0.0
    out = {
        "preset": name, "config": cfg, "src_dims": [sw, sh], "dims": [tw, th],
        "capture_ms": common.stats(cap_ms), "conv_resize_ms": common.stats(conv_ms),
        "encode_ms": common.stats(enc_ms), "total_ms": common.stats(tot_ms),
        "fps_at_mean_total": round(fps_at_mean, 1),
        "meets_target_fps": fps_at_mean >= cfg["fps"],
        "jpeg_kib": {"mean": round(float(np.mean(sizes)) / 1024, 1),
                     "min": round(min(sizes) / 1024, 1), "max": round(max(sizes) / 1024, 1)},
        "frame": {"ok": frame_ok, "code": frame_code, "why": frame_why, "frame_len": frame_len,
                  "header_hex": header_hex, "header_len": 24,
                  "jpeg_bytes_at_20_be": int(header_hex[40:48], 16) if len(header_hex) >= 48 else None,
                  "fits_512k_limit": frame_len <= frame_header.MAX_FRAME_BYTES},
        "samples": rows,
    }
    return out, last_small


def filter_tradeoff(still_full: Image.Image, sw: int, sh: int, tw: int, th: int,
                    quality: int, iterations: int = 6) -> list[dict]:
    filters = [
        ("NEAREST", Image.Resampling.NEAREST),
        ("BOX", Image.Resampling.BOX),
        ("BILINEAR", Image.Resampling.BILINEAR),
        ("HAMMING", Image.Resampling.HAMMING),
        ("BICUBIC", Image.Resampling.BICUBIC),
        ("LANCZOS", Image.Resampling.LANCZOS),
    ]
    encoded: dict[str, tuple[bytes, float, np.ndarray]] = {}
    rows: list[dict] = []
    for fname, f in filters:
        times = []
        jpeg = b""
        for _ in range(iterations):
            t0 = time.perf_counter()
            small = still_full.resize((tw, th), f)
            jpeg = encode_jpeg(small, quality)
            times.append((time.perf_counter() - t0) * 1e3)
        arr = np.asarray(Image.open(io.BytesIO(jpeg)).convert("RGB"))
        encoded[fname] = (jpeg, float(np.mean(times)), arr)
    ref = encoded["LANCZOS"][2]
    for fname, _ in filters:
        jpeg, mean_ms, arr = encoded[fname]
        rows.append({"filter": fname, "resize_encode_ms_mean": round(mean_ms, 2),
                     "jpeg_kib": round(len(jpeg) / 1024, 1), "psnr_vs_lanczos_db": round(psnr(arr, ref), 2)})
    return rows


def stretch_bench(left: int, top: int, sw: int, sh: int, tw: int, th: int,
                  quality: int, mode: int, samples: int) -> dict:
    rows = []
    try:
        with GdiStretchCapture(left, top, sw, sh, tw, th, mode=mode) as cap:
            jpeg = b""
            for i in range(samples):
                t0 = time.perf_counter()
                raw = cap.capture()
                t1 = time.perf_counter()
                img = _from_bgra(raw, tw, th)
                t2 = time.perf_counter()
                jpeg = encode_jpeg(img, quality)
                t3 = time.perf_counter()
                rows.append({"stretch_ms": (t1 - t0) * 1e3, "wrap_ms": (t2 - t1) * 1e3,
                             "encode_ms": (t3 - t2) * 1e3, "total_ms": (t3 - t0) * 1e3,
                             "jpeg_bytes": len(jpeg)})
            arr = np.asarray(Image.open(io.BytesIO(jpeg)).convert("RGB"))
        return {"ok": True, "mode": mode, "capture_ms": common.stats([r["stretch_ms"] for r in rows]),
                "encode_ms": common.stats([r["encode_ms"] for r in rows]),
                "total_ms": common.stats([r["total_ms"] for r in rows]),
                "fps_at_mean_total": round(1000.0 / float(np.mean([r["total_ms"] for r in rows])), 1),
                "jpeg_kib": round(float(np.mean([r["jpeg_bytes"] for r in rows])) / 1024, 1),
                "samples": rows}, arr
    except Exception as exc:  # pragma: no cover - reported, not raised
        return {"ok": False, "mode": mode, "error": repr(exc)}, None


def grab_pipeline(tw: int, th: int, quality: int, samples: int) -> dict:
    rows = []
    for _ in range(samples):
        t0 = time.perf_counter()
        im = ImageGrab.grab()
        t1 = time.perf_counter()
        small = im.resize((tw, th), Image.Resampling.BILINEAR) if im.size != (tw, th) else im
        t2 = time.perf_counter()
        jpeg = encode_jpeg(small, quality)
        t3 = time.perf_counter()
        rows.append({"grab_ms": (t1 - t0) * 1e3, "resize_ms": (t2 - t1) * 1e3,
                     "encode_ms": (t3 - t2) * 1e3, "total_ms": (t3 - t0) * 1e3,
                     "jpeg_bytes": len(jpeg)})
    tot = [r["total_ms"] for r in rows]
    return {"grab_ms": common.stats([r["grab_ms"] for r in rows]),
            "resize_ms": common.stats([r["resize_ms"] for r in rows]),
            "encode_ms": common.stats([r["encode_ms"] for r in rows]),
            "total_ms": common.stats(tot),
            "fps_at_mean_total": round(1000.0 / float(np.mean(tot)), 1),
            "jpeg_kib": round(float(np.mean([r["jpeg_bytes"] for r in rows])) / 1024, 1),
            "samples": rows}


def main() -> int:
    common.ensure_utf8_stdio()
    ap = argparse.ArgumentParser()
    ap.add_argument("--samples", type=int, default=12)
    ap.add_argument("--warmup", type=int, default=2)
    ap.add_argument("--skip-stretch", action="store_true")
    ap.add_argument("--skip-filters", action="store_true")
    args = ap.parse_args()

    common.enable_dpi_awareness()
    mons = common.enumerate_monitors()
    prim = next(m for m in mons if m.get("primary"))
    left, top, sw, sh = prim["rect"]
    print(f"primary monitor: rect=({left},{top},{sw}x{sh}) scale={prim.get('scale_percent')}%")

    result: dict = {
        "monitor": {"rect": prim["rect"], "scale_percent": prim.get("scale_percent"), "count": len(mons)},
        "samples_per_preset": args.samples, "jpeg_subsampling": "4:2:0",
        "resize_filter": "BILINEAR", "presets": {},
    }
    bufsize = sw * sh * 4
    buf = (ctypes.c_ubyte * bufsize)()
    still_full: Image.Image | None = None
    balanced_img: Image.Image | None = None
    with GdiScreenCapture(left, top, sw, sh) as cap:
        cap.capture_into(buf)  # warm
        for name, cfg in PRESETS.items():
            out, small = bench_preset(cap, buf, left, top, sw, sh, name, cfg, args.samples, args.warmup)
            result["presets"][name] = out
            if name == "balanced":
                balanced_img = small
            p = out
            print(f"[{name:8s}] dims={p['dims']} cap={p['capture_ms']['mean']:.1f}ms "
                  f"resize={p['conv_resize_ms']['mean']:.1f}ms enc={p['encode_ms']['mean']:.1f}ms "
                  f"total={p['total_ms']['mean']:.1f}ms ({p['fps_at_mean_total']} fps, target {cfg['fps']}) "
                  f"jpeg={p['jpeg_kib']['mean']}KiB frame_ok={p['frame']['ok']}")
            still_full = _from_bgra(buf, sw, sh).copy()
        # snapshots for later comparisons
        if still_full is None:
            cap.capture_into(buf)
            still_full = _from_bgra(buf, sw, sh).copy()
        result["presets"]["balanced"].setdefault("notes", {})
        result["presets"]["balanced"]["notes"]["exact_encode_dims"] = [sw, sh]

    # --- resize filter trade-off at balanced --------------------------------
    if not args.skip_filters and balanced_img is not None:
        b = PRESETS["balanced"]
        tw, th = fit_dims(sw, sh, b["long_edge"])
        rows = filter_tradeoff(still_full, sw, sh, tw, th, b["quality"])
        result["resize_filters_balanced"] = rows
        print("filters@balanced:", [(r["filter"], r["resize_encode_ms_mean"], r["jpeg_kib"], r["psnr_vs_lanczos_db"]) for r in rows])

        # quality anchor: PIL LANCZOS vs BILINEAR at balanced
        ref_l = still_full.resize((tw, th), Image.Resampling.LANCZOS)
        ref_b = still_full.resize((tw, th), Image.Resampling.BILINEAR)
        result["balanced_filter_psnr_lanczos_vs_bilinear_db"] = round(psnr(np.asarray(ref_l), np.asarray(ref_b)), 2)

    # --- experimental GDI StretchBlt direct capture+downscale ---------------
    if not args.skip_stretch:
        stretch: dict = {}
        for name in ("balanced", "high"):
            cfg = PRESETS[name]
            tw, th = fit_dims(sw, sh, cfg["long_edge"])
            for mode_name, mode in (("HALFTONE", HALFTONE), ("COLORONCOLOR", COLORONCOLOR)):
                res, arr = stretch_bench(left, top, sw, sh, tw, th, cfg["quality"], mode, max(6, args.samples // 2))
                if res.get("ok") and arr is not None and name == "balanced" and balanced_img is not None:
                    ref = np.asarray(balanced_img)
                    res["psnr_jpeg_vs_pil_bilinear_jpeg_db"] = round(psnr(arr, ref), 2)
                stretch[f"{name}:{mode_name}"] = res
                if res.get("ok"):
                    print(f"stretch[{name}:{mode_name}] cap={res['capture_ms']['mean']:.1f}ms "
                          f"enc={res['encode_ms']['mean']:.1f}ms total={res['total_ms']['mean']:.1f}ms "
                          f"({res['fps_at_mean_total']} fps) jpeg={res['jpeg_kib']}KiB"
                          + (f" psnr_vs_pil={res.get('psnr_jpeg_vs_pil_bilinear_jpeg_db')}" if res.get("psnr_jpeg_vs_pil_bilinear_jpeg_db") else ""))
                else:
                    print(f"stretch[{name}:{mode_name}] FAILED: {res.get('error')}")
        result["stretchblt"] = stretch

    # --- Pillow ImageGrab reference for balanced ----------------------------
    b = PRESETS["balanced"]
    tw, th = fit_dims(sw, sh, b["long_edge"])
    result["imagegrab_balanced"] = grab_pipeline(tw, th, b["quality"], max(5, args.samples // 2))
    g = result["imagegrab_balanced"]
    print(f"[grab balanced] grab={g['grab_ms']['mean']:.1f}ms total={g['total_ms']['mean']:.1f}ms ({g['fps_at_mean_total']} fps)")

    # --- frame header self test anchor --------------------------------------
    ft = frame_header.self_test()
    result["frame_header_selftest"] = {"passed": ft["passed"], "failed": ft["failed"]}

    path = common.save_result("preset_bench", result)
    print(f"[saved] {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
