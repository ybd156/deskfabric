"""Session / desktop boundary probe for the PC Agent (t4 spike).

Answers the questions a remote-desktop host must know at runtime:

  * Am I elevated? What integrity level is this process? (UIPI matters)
  * Which input desktop is active?  "Default" = normal interactive desktop;
    "Winlogon" / open failure = lock screen / UAC secure desktop / sign-in UI,
    where injected input and GDI capture are NOT usable.
  * Which WTS session am I in, and is it active / console / RDP?
  * Is a screen saver running? What is the foreground window?

Because the agent cannot create a real UAC secure desktop or lock the session
without locking the operator out (unlock needs the user's password), this
script provides:

  python probe_limits.py                       one-shot snapshot -> results/limits_probe.json
  python probe_limits.py --watch 60            poll for 60 s, log every state transition
                                               -> results/desktop_watch.json

  How to observe the lock screen for real (manual, non-destructive):
    1. start   python experiments/pc/probe_limits.py --watch 120
    2. press   Win+L   (or  Ctrl+Alt+Del  / trigger a UAC prompt)
    3. unlock / dismiss the UAC prompt
    4. read the printed transitions: input_desktop should flip
       Default -> Winlogon -> Default (and foreground hwnd goes 0/LogonUI).

  The watch mode is what the production host loop should poll cheaply
  (OpenInputDesktop + GetUserObjectInformationW, <1 ms) between frames to
  pause capture/input while the secure desktop is up.
"""
from __future__ import annotations

import argparse
import ctypes
import json
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import common  # noqa: E402

HERE = Path(__file__).resolve().parent
SECURE_DESKTOP_NAMES = {"Winlogon", "SecureDesktop", "LockScreen", "Default"}


def is_admin() -> bool:
    try:
        return bool(ctypes.windll.shell32.IsUserAnAdmin())
    except Exception:
        return False


def snapshot() -> dict:
    """One-shot boundary snapshot (cheap; safe to call at startup)."""
    desk = common.input_desktop_info()
    sn = {
        "t": time.time(),
        "pid": __import__("os").getpid(),
        "admin": is_admin(),
        "integrity": common.integrity_level(),
        "awareness": common.current_awareness(),
        "virtual_screen": common.virtual_screen_rect(),
        "monitors": common.enumerate_monitors(),
        "session": common.session_info(),
        "desktop": desk,
        "foreground": common.foreground_window(),
        "screen_saver_running": common.screen_saver_running(),
        "cursor": list(common.cursor_pos()),
    }
    # Heuristic for "the normal interactive desktop is NOT the input desktop",
    # i.e. lock screen / UAC secure desktop / sign-in screen is showing.
    name = (desk or {}).get("input_desktop")
    sn["secure_desktop_active"] = bool(name and name != "Default")
    sn["input_desktop_open_failed"] = not bool((desk or {}).get("open_input_desktop_ok"))
    sn["input_blocked_reason"] = (
        "secure_desktop" if sn["secure_desktop_active"]
        else ("input_desktop_unavailable" if sn["input_desktop_open_failed"] else None)
    )
    return sn


def _lite_state() -> dict:
    """Minimal fields for the watch loop (cheap: one OpenInputDesktop + fg)."""
    desk = common.input_desktop_info()
    fg = common.foreground_window()
    return {
        "t": round(time.time(), 3),
        "mono": round(time.monotonic(), 3),
        "input_desktop": (desk or {}).get("input_desktop"),
        "open_ok": bool((desk or {}).get("open_input_desktop_ok")),
        "fg_hwnd": fg.get("hwnd"),
        "fg_title": (fg.get("title") or "")[:80],
        "fg_class": fg.get("class"),
    }


def watch(seconds: float, interval: float = 0.25) -> dict:
    """Poll desktop/foreground state; log only transitions (bounded memory)."""
    t_end = time.monotonic() + seconds
    transitions: list[dict] = []
    samples = 0
    last_key = None
    last = None

    def key_of(st: dict):
        return (st["input_desktop"], st["open_ok"])

    while time.monotonic() < t_end:
        st = _lite_state()
        samples += 1
        k = key_of(st)
        if k != last_key:
            rec = dict(st, event="transition" if last_key is not None else "start")
            transitions.append(rec)
            last_key = k
        last = st
        time.sleep(interval)
    return {
        "seconds": seconds, "interval_s": interval, "samples": samples,
        "transitions": transitions, "last": last,
        "note": "Win+L / UAC 交互不会由脚本触发; 运行中手动锁屏或触发 UAC 可观察 Default<->Winlogon 迁移",
    }


def do_watch(args: argparse.Namespace) -> int:
    common.ensure_utf8_stdio()
    res = watch(args.watch, args.interval)
    res["initial_snapshot"] = snapshot()
    for tr in res["transitions"]:
        print(f"[{tr['event']}] t={tr['t']} input_desktop={tr['input_desktop']} open_ok={tr['open_ok']} "
              f"fg=0x{tr['fg_hwnd'] or 0:x} {tr['fg_class']} {tr['fg_title']!r}")
    print(f"[watch] {res['samples']} samples, {len(res['transitions'])} transitions in {args.watch}s")
    path = common.save_result(args.out or "desktop_watch", res)
    print(f"[saved] {path}")
    return 0


def main() -> int:
    common.ensure_utf8_stdio()
    ap = argparse.ArgumentParser(description="Session/desktop/secure-desktop boundary probe")
    ap.add_argument("--watch", type=float, default=0.0, metavar="SECONDS",
                    help="poll for SECONDS and log transitions (0 = one-shot snapshot)")
    ap.add_argument("--interval", type=float, default=0.25, help="watch poll interval seconds")
    ap.add_argument("--out", default=None, help="result name (results/<name>.json)")
    args = ap.parse_args()
    if args.watch > 0:
        return do_watch(args)
    common.enable_dpi_awareness()
    sn = snapshot()
    print(json.dumps({k: v for k, v in sn.items() if k != "monitors"}, ensure_ascii=False, indent=2))
    path = common.save_result(args.out or "limits_probe", sn)
    print(f"[saved] {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
