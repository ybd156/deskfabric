"""Probe the Windows PC host environment relevant to a remote-desktop agent.

Records (no side effects beyond a screen grab in a child process):
  * OS / Python / Pillow versions, elevation, integrity level, session type
  * DPI awareness behaviour: unaware process vs SetProcessDpiAwarenessContext
    (PER_MONITOR_AWARE_V2), and Pillow's implicit awareness side effect
  * Monitor layout: physical rects, work area, effective DPI and scale %
  * Input desktop / thread desktop names (Default vs Winlogon)
  * Foreground window, screensaver state

Usage:
    python probe_env.py [--out-dir DIR]
"""
from __future__ import annotations

import argparse
import ctypes
import json
import platform
import subprocess
import sys
import time
from pathlib import Path

import common
from common import (
    RESULTS_DIR, enable_dpi_awareness, enumerate_monitors, cursor_pos,
    foreground_window, input_desktop_info, integrity_level, screen_saver_running,
    session_info, utc_now, virtual_screen_rect,
)

PILLOW_DPI_CHILD = r"""
import ctypes, json
import PIL
from PIL import ImageGrab
u = ctypes.windll.user32
def snap():
    ctx = u.GetThreadDpiAwarenessContext()
    aw = u.GetAwarenessFromDpiAwarenessContext(ctypes.c_void_p(ctx))
    return {"awareness": aw, "cx": u.GetSystemMetrics(0), "cy": u.GetSystemMetrics(1)}
before = snap()
im = ImageGrab.grab()
after = snap()
print(json.dumps({"pillow": PIL.__version__, "before_grab": before, "grab_size": list(im.size), "after_grab": after}))
"""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", default=str(RESULTS_DIR))
    args = parser.parse_args()

    common.ensure_utf8_stdio()
    result: dict = {}

    # 1. Awareness before we touch anything (fresh process => unaware).
    result["awareness_initial"] = common.current_awareness()
    result["virtual_screen_unaware"] = virtual_screen_rect()
    result["cursor_pos_unaware"] = cursor_pos()

    # 2. Promote to per-monitor-v2 and re-measure.
    result["dpi_promotion"] = enable_dpi_awareness()
    result["virtual_screen_aware"] = virtual_screen_rect()
    result["monitors"] = enumerate_monitors()
    result["cursor_pos_aware"] = cursor_pos()

    # 3. Pillow's own DPI side effect, measured in a clean child process.
    try:
        cp = subprocess.run(
            [sys.executable, "-c", PILLOW_DPI_CHILD],
            capture_output=True, text=True, timeout=60, encoding="utf-8")
        if cp.returncode == 0 and cp.stdout.strip():
            result["pillow_child"] = json.loads(cp.stdout.strip().splitlines()[-1])
        else:
            result["pillow_child"] = {"error": cp.stderr[-500:]}
    except Exception as exc:  # pragma: no cover
        result["pillow_child"] = {"error": repr(exc)}

    # 4. Session / desktop / integrity / misc.
    result["session"] = session_info()
    result["integrity"] = integrity_level()
    result["desktop"] = input_desktop_info()
    result["foreground"] = foreground_window()
    result["screensaver_running"] = screen_saver_running()

    # 5. Static versions.
    try:
        import PIL
        pillow_version = PIL.__version__
    except Exception:
        pillow_version = None
    try:
        import numpy
        numpy_version = numpy.__version__
    except Exception:
        numpy_version = None
    result["versions"] = {
        "windows": platform.platform(),
        "winver": platform.win32_ver(),
        "python": sys.version.split()[0],
        "pillow": pillow_version,
        "numpy": numpy_version,
    }

    path = common.save_result("env_probe", result, out_dir=Path(args.out_dir))
    common_ok = True
    print(json.dumps(result, ensure_ascii=False, indent=2))
    print(f"\n[saved] {path}")
    return 0 if common_ok else 1


if __name__ == "__main__":
    sys.exit(main())
