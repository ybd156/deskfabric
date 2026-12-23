"""Tk target window that records injected mouse/keyboard events to JSONL.

Spawned by verify_input.py as a child process.  Runs with per-monitor DPI
awareness so Tk coordinates and Win32 coordinates are both physical pixels.

Writes one JSON object per line to --log:
  {"t": <perf_counter_ns>, "type": "btn-down"|"btn-up"|"wheel"|"key-down"|
        "key-up"|"motion"|"entry"|"focus", ...}
Writes --ready (JSON) once the window is mapped + focused, and prints READY.
"""
from __future__ import annotations

import argparse
import ctypes
import ctypes.wintypes as wt
import json
import os
import sys
import time
import tkinter as tk

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import enable_dpi_awareness  # noqa: E402

user32 = ctypes.WinDLL("user32", use_last_error=True)
user32.GetAncestor.argtypes = [wt.HWND, wt.UINT]
user32.GetAncestor.restype = wt.HWND
user32.GetWindowRect.argtypes = [wt.HWND, ctypes.POINTER(wt.RECT)]
user32.GetWindowRect.restype = wt.BOOL
GA_ROOT = 2


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--x", type=int, default=360)
    ap.add_argument("--y", type=int, default=300)
    ap.add_argument("--w", type=int, default=760)
    ap.add_argument("--h", type=int, default=460)
    ap.add_argument("--log", required=True)
    ap.add_argument("--ready", required=True)
    ap.add_argument("--title", default="t4-input-target")
    args = ap.parse_args()

    enable_dpi_awareness()

    root = tk.Tk()
    root.title(args.title)
    root.geometry(f"{args.w}x{args.h}+{args.x}+{args.y}")
    root.attributes("-topmost", True)
    root.configure(bg="#f4f1ea")

    entry = tk.Entry(root, font=("Segoe UI", 16))
    entry.pack(fill="x", padx=12, pady=(14, 8))
    hint = tk.Label(
        root, bg="#f4f1ea", justify="left",
        text="t4 input target\nAll mouse / wheel / keyboard events are logged to JSONL.",
        font=("Segoe UI", 11))
    hint.pack(anchor="w", padx=12, pady=4)
    area = tk.Frame(root, bg="#dfe8f2")
    area.pack(fill="both", expand=True, padx=12, pady=(8, 12))

    log_file = open(args.log, "w", encoding="utf-8", buffering=1)

    def emit(kind: str, **kw):
        rec = {"t": time.perf_counter_ns(), "type": kind}
        rec.update(kw)
        try:
            log_file.write(json.dumps(rec, ensure_ascii=False) + "\n")
            log_file.flush()
        except Exception:
            pass

    def on_btn_down(e):
        emit("btn-down", button=int(e.num), x=int(e.x), y=int(e.y),
             x_root=int(e.x_root), y_root=int(e.y_root), state=int(e.state), widget=str(e.widget))

    def on_btn_up(e):
        emit("btn-up", button=int(e.num), x=int(e.x), y=int(e.y),
             x_root=int(e.x_root), y_root=int(e.y_root), state=int(e.state), widget=str(e.widget))

    def on_wheel(e):
        emit("wheel", delta=int(e.delta), x=int(e.x), y=int(e.y),
             x_root=int(e.x_root), y_root=int(e.y_root), state=int(e.state))

    def on_key_down(e):
        emit("key-down", keysym=str(e.keysym), keycode=int(e.keycode),
             char=str(e.char), char_ord=ord(e.char) if e.char else 0,
             state=int(e.state), x_root=int(e.x_root), y_root=int(e.y_root))

    def on_key_up(e):
        emit("key-up", keysym=str(e.keysym), keycode=int(e.keycode),
             char=str(e.char), char_ord=ord(e.char) if e.char else 0, state=int(e.state))
        emit("entry", value=entry.get())

    def on_motion(e):
        emit("motion", x=int(e.x), y=int(e.y), x_root=int(e.x_root), y_root=int(e.y_root), state=int(e.state))

    def on_focus_in(_e):
        emit("focus", active=True)

    root.bind_all("<ButtonPress>", on_btn_down)
    root.bind_all("<ButtonRelease>", on_btn_up)
    root.bind_all("<MouseWheel>", on_wheel)
    root.bind_all("<KeyPress>", on_key_down)
    root.bind_all("<KeyRelease>", on_key_up)
    root.bind_all("<Motion>", on_motion)
    root.bind_all("<FocusIn>", on_focus_in)

    state = {"n": 0}

    def focus_loop():
        # Keep the target focused and topmost so injected keys land here.
        try:
            if root.focus_get() is None or root.focus_get() is not entry:
                entry.focus_set()
            root.lift()
            root.attributes("-topmost", True)
        except Exception:
            pass
        state["n"] += 1
        root.after(120, focus_loop)

    root.update_idletasks()
    root.update()
    root.deiconify()
    root.lift()
    root.focus_force()
    entry.focus_set()
    root.update()
    root.after(120, focus_loop)

    root.update()
    time.sleep(0.05)
    root.update()

    client_tk = root.winfo_id()
    frame_hwnd = int(root.wm_frame(), 16)
    root_hwnd = user32.GetAncestor(int(client_tk), GA_ROOT) or frame_hwnd

    rc = wt.RECT()
    user32.GetWindowRect(int(root_hwnd), ctypes.byref(rc))

    ex, ey = entry.winfo_rootx(), entry.winfo_rooty()
    ew, eh = entry.winfo_width(), entry.winfo_height()
    info = {
        "pid": os.getpid(),
        "title": args.title,
        "hwnd": int(root_hwnd),
        "client_origin": [int(root.winfo_rootx()), int(root.winfo_rooty())],
        "client_size": [int(root.winfo_width()), int(root.winfo_height())],
        "window_rect": [rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top],
        "entry_rect": [int(ex), int(ey), int(ew), int(eh)],
        "entry_center": [int(ex + ew // 2), int(ey + eh // 2)],
        "scaling": float(root.tk.call("tk", "scaling")),
        "t": time.perf_counter_ns(),
    }
    tmp = args.ready + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(info, f)
    os.replace(tmp, args.ready)
    print("READY", json.dumps(info), flush=True)

    try:
        root.mainloop()
    finally:
        try:
            log_file.close()
        except Exception:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
