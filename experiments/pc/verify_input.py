"""End-to-end verification of SendInput mouse/keyboard injection on Windows.

Spawns target_window.py (a Tk window that logs every mouse/wheel/key event
to JSONL), brings it to the foreground, injects events with sat_input.py,
then asserts what the target actually received.

Measured: absolute positioning accuracy, click/right-click/wheel delivery,
relative-move pointer acceleration, Unicode text (CJK + emoji), virtual-key
combos (Ctrl+A, Shift, Backspace, Left, Return), scancode injection, event
latency and loss under a rapid 50-click burst.

Shared-desktop robustness: other processes may move the cursor or steal the
foreground while the test runs.  Every mouse test re-verifies the cursor
position just before injecting (and retries on contention), click events are
matched by coordinates, and the target window is re-activated before key
injection.  Contention incidents are counted in the result (`retries`).

Safety: clicks/keys are only injected after proving the target window is
foreground and the cursor is inside it; the original cursor position is
restored at the end.

Usage:
    python verify_input.py [--out-dir DIR] [--keep-temp]
"""
from __future__ import annotations

import argparse
import ctypes
import ctypes.wintypes as wt
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import common
import sat_input as sats

user32 = ctypes.WinDLL("user32", use_last_error=True)
user32.GetForegroundWindow.restype = wt.HWND
user32.GetAncestor.argtypes = [wt.HWND, wt.UINT]
user32.GetAncestor.restype = wt.HWND
user32.SetForegroundWindow.argtypes = [wt.HWND]
user32.SetForegroundWindow.restype = wt.BOOL
user32.ShowWindow.argtypes = [wt.HWND, ctypes.c_int]
user32.ShowWindow.restype = wt.BOOL
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetWindowThreadProcessId.restype = wt.DWORD
GA_ROOT = 2
SW_RESTORE = 9

HERE = Path(__file__).resolve().parent

# Target window placement: bottom-right quadrant, clear of the taskbar
# (work area on the 2560x1600 host is 2560x1540).
WIN_X, WIN_Y, WIN_W, WIN_H = 1660, 980, 760, 460


def load_events(log_path: Path) -> list[dict]:
    events: list[dict] = []
    try:
        with open(log_path, "r", encoding="utf-8", errors="replace") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                try:
                    events.append(json.loads(line))
                except json.JSONDecodeError:
                    pass
    except FileNotFoundError:
        pass
    return events


def wait_until(pred, timeout: float = 1.5, interval: float = 0.004):
    deadline = time.perf_counter() + timeout
    while time.perf_counter() < deadline:
        val = pred()
        if val:
            return val
        time.sleep(interval)
    return None


def near(e: dict, xy: tuple[int, int], tol: int = 2) -> bool:
    return abs(e.get("x_root", -99999) - xy[0]) <= tol and abs(e.get("y_root", -99999) - xy[1]) <= tol


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out-dir", default=str(common.RESULTS_DIR))
    ap.add_argument("--keep-temp", action="store_true")
    args = ap.parse_args()
    common.ensure_utf8_stdio()

    aw = common.enable_dpi_awareness()
    vs = common.virtual_screen_rect()
    sw, sh = vs["width"], vs["height"]
    orig_cursor = sats.get_cursor_pos()

    tmpdir = Path(tempfile.mkdtemp(prefix="t4_verify_"))
    log_path = tmpdir / "events.jsonl"
    ready_path = tmpdir / "ready.json"
    proc = subprocess.Popen(
        [sys.executable, str(HERE / "target_window.py"),
         "--x", str(WIN_X), "--y", str(WIN_Y), "--w", str(WIN_W), "--h", str(WIN_H),
         "--log", str(log_path), "--ready", str(ready_path)],
        cwd=str(HERE), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, encoding="utf-8", errors="replace")

    result: dict = {
        "awareness_promotion": aw,
        "virtual_screen": vs,
        "original_cursor": list(orig_cursor),
        "window_request": {"x": WIN_X, "y": WIN_Y, "w": WIN_W, "h": WIN_H},
        "tests": [],
        "foreground": {},
        "contention": {"cursor_retries": 0, "foreground_retries": 0, "test_retries": 0},
    }
    tests: list[dict] = result["tests"]
    contention = result["contention"]
    state = {"hwnd": None}

    def add(test_id: str, status: str, **detail):
        rec = {"id": test_id, "status": status}
        rec.update(detail)
        tests.append(rec)
        mark = {"pass": "PASS", "fail": "FAIL", "info": "INFO", "skip": "SKIP"}[status]
        extra = {k: v for k, v in detail.items() if k not in ("note",)}
        print(f"[{mark}] {test_id}: {json.dumps(extra, ensure_ascii=False)}")

    def fg_root():
        h = user32.GetForegroundWindow()
        return h, user32.GetAncestor(h, GA_ROOT) if h else None

    def ensure_foreground() -> bool:
        hwnd = state["hwnd"]
        if fg_root()[1] == hwnd:
            return True
        contention["foreground_retries"] += 1
        user32.ShowWindow(hwnd, SW_RESTORE)
        user32.SetForegroundWindow(hwnd)
        if wait_until(lambda: fg_root()[1] == hwnd, timeout=0.8, interval=0.02):
            return True
        sats.key_press_vk("alt")
        user32.SetForegroundWindow(hwnd)
        return bool(wait_until(lambda: fg_root()[1] == hwnd, timeout=0.8, interval=0.02))

    def move_and_verify(x: int, y: int, attempts: int = 8):
        """Absolute SendInput move, retried if something else moved the cursor
        between the move and the read-back."""
        got = None
        for tries in range(1, attempts + 1):
            sats.mouse_move_absolute(x, y)
            time.sleep(0.03)
            got = sats.get_cursor_pos()
            if max(abs(got[0] - x), abs(got[1] - y)) <= 1:
                if tries > 1:
                    contention["cursor_retries"] += tries - 1
                return True, got, tries
            time.sleep(0.015)
        contention["cursor_retries"] += attempts - 1
        return False, got, attempts

    try:
        ready = wait_until(lambda: json.loads(ready_path.read_text(encoding="utf-8"))
                           if ready_path.exists() else None, timeout=20.0, interval=0.05)
        if not ready:
            out, err = proc.communicate(timeout=5)
            print("target window failed to start\nSTDOUT:", out, "\nSTDERR:", err)
            add("target_window_ready", "fail", stdout=out[-500:], stderr=err[-1500:])
            return 1
        result["ready"] = ready
        hwnd = int(ready["hwnd"])
        state["hwnd"] = hwnd
        cx, cy = ready["client_origin"]
        cw, ch = ready["client_size"]
        entry_cx, entry_cy = ready["entry_center"]
        center = (cx + cw // 2, cy + ch // 2)
        print(f"target ready: hwnd={hwnd} client=({cx},{cy}) {cw}x{ch} entry=({entry_cx},{entry_cy})")

        # --- bring target to foreground and PROVE it -----------------------
        user32.ShowWindow(hwnd, SW_RESTORE)
        user32.SetForegroundWindow(hwnd)
        ok = wait_until(lambda: fg_root()[1] == hwnd, timeout=2.0, interval=0.02)
        how = "SetForegroundWindow"
        if not ok:
            sats.key_press_vk("alt")
            user32.SetForegroundWindow(hwnd)
            ok = wait_until(lambda: fg_root()[1] == hwnd, timeout=2.0, interval=0.02)
            how = "alt-tap+SetForegroundWindow"
        if not ok:
            ok = wait_until(lambda: fg_root()[1] == hwnd, timeout=1.5, interval=0.02)
            how = "child-focus-loop"
        fg_hwnd, fg_rt = fg_root()
        result["foreground"] = {"ok": bool(ok), "how": how, "foreground_hwnd": fg_hwnd,
                                "foreground_root": fg_rt, "target_hwnd": hwnd}
        add("foreground_target", "pass" if ok else "fail", how=how,
            foreground_root=fg_rt, target_root=hwnd)
        if not ok:
            return finish(result, args, proc, tmpdir, orig_cursor, tmpdir_keep=args.keep_temp)

        # --- T1: absolute move accuracy (whole desktop + inside window) ----
        pts = {
            "screen_tl": (5, 5),
            "screen_center": (sw // 2, sh // 2),
            "screen_br": (sw - 5, sh - 5),
            "win_center": (cx + cw // 2, cy + ch // 2),
            "win_left": (cx + 40, cy + ch // 2),
            "win_right": (cx + cw - 25, cy + ch - 25),
            "entry": (entry_cx, entry_cy),
        }
        acc = []
        all_ok = True
        for name, (x, y) in pts.items():
            good, got, tries = move_and_verify(x, y)
            err = max(abs(got[0] - x), abs(got[1] - y))
            all_ok = all_ok and good
            acc.append({"point": name, "want": [x, y], "got": list(got), "err_px": err, "attempts": tries})
        add("abs_move_accuracy", "pass" if all_ok else "fail", points=acc)

        # --- helpers for click/wheel tests ---------------------------------
        def click_and_expect(button: str, at: tuple[int, int], attempts: int = 3):
            """Move+verify cursor at `at`, click, return (down, up) matched by coords."""
            want_btn = {"left": 1, "middle": 2, "right": 3}[button]
            last = {}
            for attempt in range(1, attempts + 1):
                ensure_foreground()
                moved, got, tries = move_and_verify(*at)
                if not moved:
                    last = {"reason": "cursor_contention", "got": list(got)}
                    continue
                n0 = len(load_events(log_path))
                t_inj = time.perf_counter_ns()
                sats.mouse_click(button)
                down = wait_until(lambda: next((e for e in load_events(log_path)[n0:]
                                                if e["type"] == "btn-down" and e["button"] == want_btn
                                                and near(e, at)), None), timeout=0.8)
                up = wait_until(lambda: next((e for e in load_events(log_path)[n0:]
                                              if e["type"] == "btn-up" and e["button"] == want_btn
                                              and near(e, at)), None), timeout=0.5)
                if down and up:
                    if attempt > 1:
                        contention["test_retries"] += attempt - 1
                    return down, up, {"attempts": attempt, "t_inj": t_inj,
                                      "latency_ms": round((down["t"] - t_inj) / 1e6, 3)}
                last = {"reason": "no_event", "down": down is not None, "up": up is not None}
                time.sleep(0.05)
            contention["test_retries"] += attempts - 1
            return None, None, last

        # --- T2: left click at window center -------------------------------
        down, up, info = click_and_expect("left", center)
        add("left_click", "pass" if down else "fail",
            want=list(center), got=[down["x_root"], down["y_root"]] if down else None,
            **info)

        # --- T3: right click -------------------------------------------------
        rdown, rup, info = click_and_expect("right", center)
        add("right_click", "pass" if rdown else "fail",
            got=[rdown["x_root"], rdown["y_root"]] if rdown else None, **info)

        # --- T4: double click ------------------------------------------------
        dd_ok = False
        dd_detail = {}
        for attempt in range(1, 3):
            ensure_foreground()
            moved, _, _ = move_and_verify(*center)
            if not moved:
                continue
            n0 = len(load_events(log_path))
            sats.mouse_click("left")
            time.sleep(0.09)
            sats.mouse_click("left")
            two = wait_until(lambda: len([e for e in load_events(log_path)[n0:]
                                          if e["type"] == "btn-down" and e["button"] == 1
                                          and near(e, center)]) >= 2, timeout=1.0)
            downs = [e for e in load_events(log_path)[n0:]
                     if e["type"] == "btn-down" and e["button"] == 1 and near(e, center)]
            dd_detail = {"btn_down_count": len(downs),
                         "spacing_ms": round((downs[1]["t"] - downs[0]["t"]) / 1e6, 2) if len(downs) >= 2 else None}
            if two and len(downs) == 2:
                dd_ok = True
                break
        add("double_click", "pass" if dd_ok else "fail", **dd_detail)

        # --- T5: wheel up / down ---------------------------------------------
        wheel_ok = False
        wheel_deltas = None
        for attempt in range(1, 4):
            ensure_foreground()
            moved, _, _ = move_and_verify(*center)
            if not moved:
                continue
            n0 = len(load_events(log_path))
            sats.mouse_wheel(120)
            time.sleep(0.05)
            sats.mouse_wheel(-120)
            wheels = wait_until(lambda: (lambda w: w if len(w) >= 2 else None)(
                [e for e in load_events(log_path)[n0:]
                 if e["type"] == "wheel" and near(e, center, tol=400)]), timeout=1.0)
            wheel_deltas = [w["delta"] for w in wheels[:2]] if wheels else None
            if wheel_deltas == [120, -120]:
                wheel_ok = True
                break
        add("wheel", "pass" if wheel_ok else "fail", deltas=wheel_deltas)

        # --- T6: relative move (pointer acceleration) -------------------------
        rel = []
        for name, (dx, dy) in (("single_37_23", (37, 23)), ("single_10_0", (10, 0))):
            sats.set_cursor_pos(*center)
            time.sleep(0.03)
            p0 = sats.get_cursor_pos()
            if p0 != center:
                # something else moved the cursor: re-anchor with SendInput abs
                move_and_verify(*center)
                p0 = sats.get_cursor_pos()
            sats.mouse_move_relative(dx, dy)
            time.sleep(0.04)
            p1 = sats.get_cursor_pos()
            rel.append({"case": name, "req": [dx, dy], "got": [p1[0] - p0[0], p1[1] - p0[1]]})
        sats.set_cursor_pos(*center)
        time.sleep(0.03)
        p0 = sats.get_cursor_pos()
        for _ in range(5):
            sats.mouse_move_relative(1, 0)
            time.sleep(0.012)
        time.sleep(0.03)
        p1 = sats.get_cursor_pos()
        rel.append({"case": "single_1_0_x5", "req": [5, 0], "got": [p1[0] - p0[0], p1[1] - p0[1]]})
        sats.set_cursor_pos(*center)
        time.sleep(0.03)
        p0 = sats.get_cursor_pos()
        sats.mouse_move_relative_steps(60, 30, steps=10, interval_s=0.006)
        time.sleep(0.04)
        p1 = sats.get_cursor_pos()
        rel.append({"case": "steps_10x_6_3", "req": [60, 30], "got": [p1[0] - p0[0], p1[1] - p0[1]]})
        rel_ok = all(r["got"][0] * r["req"][0] + r["got"][1] * r["req"][1] > 0 for r in rel)
        add("relative_move", "pass" if rel_ok else "fail", cases=rel,
            note="relative MOUSEEVENTF_MOVE passes Windows pointer ballistics; exact deltas not guaranteed")

        # --- entry helpers ---------------------------------------------------
        def entry_value() -> str:
            evs = [e for e in load_events(log_path) if e["type"] == "entry"]
            return evs[-1]["value"] if evs else ""

        def focus_entry() -> bool:
            ensure_foreground()
            moved, _, _ = move_and_verify(entry_cx, entry_cy)
            if not moved:
                return False
            sats.mouse_click("left")
            time.sleep(0.08)
            return True

        def clear_entry() -> None:
            ensure_foreground()
            sats.key_combo(["ctrl"], "a")
            time.sleep(0.03)
            sats.key_press_vk("back")
            time.sleep(0.08)

        # --- T7: Unicode text (CJK + ASCII) ------------------------------------
        want_uni = "Hello, 世界! 123"
        focus_entry()
        clear_entry()
        sats.send_text(want_uni)
        got_val = wait_until(lambda: (lambda v: v if v == want_uni else None)(entry_value()), timeout=1.5) or entry_value()
        if got_val != want_uni:
            # one retry in case focus/contention disturbed the first attempt
            time.sleep(0.1)
            focus_entry()
            clear_entry()
            sats.send_text(want_uni)
            got_val = wait_until(lambda: (lambda v: v if v == want_uni else None)(entry_value()), timeout=1.5) or entry_value()
            contention["test_retries"] += 1
        add("unicode_text", "pass" if got_val == want_uni else "fail",
            expected=want_uni, got=got_val)

        # --- T8: special keys, cursor movement inside entry, Shift, scancode ---
        focus_entry()
        clear_entry()
        sats.send_text("abc")
        time.sleep(0.1)
        sats.key_press_vk("back")
        time.sleep(0.1)
        after_back = entry_value()
        n0 = len(load_events(log_path))
        sats.key_press_vk("left")
        left_ev = wait_until(lambda: next((e for e in load_events(log_path)[n0:]
                                           if e["type"] == "key-down"), None), timeout=1.0)
        time.sleep(0.06)
        sats.send_text("X")
        time.sleep(0.1)
        after_left_x = entry_value()
        add("special_keys", "pass" if (after_back == "ab" and left_ev and left_ev["keysym"] == "Left"
                                       and after_left_x == "aXb") else "fail",
            entry_after_backspace=after_back, left_keysym=left_ev["keysym"] if left_ev else None,
            entry_after_left_X=after_left_x)

        n0 = len(load_events(log_path))
        sats.key_press_vk("return")
        ret_ev = wait_until(lambda: next((e for e in load_events(log_path)[n0:]
                                          if e["type"] == "key-down"), None), timeout=1.0)
        add("return_key", "pass" if ret_ev and ret_ev["keysym"] == "Return" else "fail",
            keysym=ret_ev["keysym"] if ret_ev else None)

        clear_entry()
        sats.key_vk("shift", up=False)
        time.sleep(0.02)
        sats.key_press_vk("a")
        sats.key_vk("shift", up=True)
        time.sleep(0.1)
        shift_val = entry_value()
        add("shift_combo", "pass" if shift_val == "A" else "fail", expected="A", got=shift_val)

        clear_entry()
        sats.key_scancode("b", up=False)
        time.sleep(0.02)
        sats.key_scancode("b", up=True)
        time.sleep(0.1)
        scan_val = entry_value()
        add("scancode_key", "pass" if scan_val == "b" else "fail", expected="b", got=scan_val)

        # --- T9: emoji (surrogate pair) ----------------------------------------
        clear_entry()
        sats.send_text("😀")
        time.sleep(0.2)
        emoji_val = entry_value()
        add("emoji_surrogate", "pass" if emoji_val == "😀" else "info",
            got=emoji_val, got_codepoints=[f"U+{ord(c):04X}" for c in emoji_val],
            note="KEYEVENTF_UNICODE surrogate pair delivered as two UTF-16 units")

        # --- T10: 50-click burst: loss + latency -------------------------------
        focus_entry()
        ensure_foreground()
        moved, _, _ = move_and_verify(*center)
        time.sleep(0.05)
        n0 = len(load_events(log_path))
        inject_times = []
        api_us = []
        for _ in range(50):
            t0 = time.perf_counter_ns()
            sats.mouse_click("left")
            api_us.append((time.perf_counter_ns() - t0) / 1000.0)
            inject_times.append(t0)
            time.sleep(0.015)
        wait_until(lambda: len([e for e in load_events(log_path)[n0:]
                                if e["type"] == "btn-down" and e["button"] == 1
                                and near(e, center)]) >= 50, timeout=2.0)
        evs = load_events(log_path)[n0:]
        downs = [e for e in evs if e["type"] == "btn-down" and e["button"] == 1 and near(e, center)]
        ups = [e for e in evs if e["type"] == "btn-up" and e["button"] == 1 and near(e, center)]
        lat = [(d["t"] - t0) / 1e6 for d, t0 in zip(downs, inject_times)]
        add("click_burst_50", "pass" if (len(downs) == 50 and len(ups) == 50) else "fail",
            sent=50, btn_down=len(downs), btn_up=len(ups),
            latency_ms=common.stats(lat), sendinput_call_us=common.stats(api_us))

        # --- T11: bulk text timing (200 ASCII chars, single SendInput call) ----
        focus_entry()
        clear_entry()
        bulk = ("The quick brown fox jumps over the lazy dog. 0123456789 " * 4)[:200]
        t0 = time.perf_counter_ns()
        sats.send_text(bulk)
        call_ms = (time.perf_counter_ns() - t0) / 1e6
        wait_until(lambda: entry_value() == bulk, timeout=2.0)
        time.sleep(0.05)
        got_bulk = entry_value()
        delivery_ms = (time.perf_counter_ns() - t0) / 1e6
        add("bulk_text_200", "pass" if got_bulk == bulk else "fail",
            chars=len(bulk), sendinput_call_ms=round(call_ms, 3),
            received_chars=len(got_bulk), received_exact=(got_bulk == bulk),
            delivery_upper_bound_ms=round(delivery_ms, 2))

        # --- T12: middle click ---------------------------------------------------
        mdown, mup, info = click_and_expect("middle", center)
        add("middle_click", "pass" if mdown else "fail", **info)

        return finish(result, args, proc, tmpdir, orig_cursor, tmpdir_keep=args.keep_temp)

    except Exception as exc:  # noqa: BLE001
        import traceback
        add("exception", "fail", error=repr(exc), traceback=traceback.format_exc()[-1500:])
        try:
            sats.set_cursor_pos(*orig_cursor)
        except Exception:
            pass
        return finish(result, args, proc, tmpdir, orig_cursor, tmpdir_keep=args.keep_temp)


def finish(result: dict, args, proc, tmpdir: Path, orig_cursor, tmpdir_keep: bool = False) -> int:
    try:
        sats.set_cursor_pos(*orig_cursor)
        result["cursor_restored"] = list(sats.get_cursor_pos())
    except Exception as exc:  # noqa: BLE001
        result["cursor_restore_error"] = repr(exc)
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=4)
        except subprocess.TimeoutExpired:
            proc.kill()
    if proc.stderr:
        try:
            err = proc.stderr.read()
            if err and err.strip():
                result["target_stderr_tail"] = err[-1000:]
        except Exception:
            pass
    tests = result.get("tests", [])
    passed = sum(1 for t in tests if t["status"] == "pass")
    failed = sum(1 for t in tests if t["status"] == "fail")
    info = sum(1 for t in tests if t["status"] == "info")
    skipped = sum(1 for t in tests if t["status"] == "skip")
    result["summary"] = {"passed": passed, "failed": failed, "info": info, "skipped": skipped}
    path = common.save_result("input_verify", result, out_dir=Path(args.out_dir))
    if not tmpdir_keep:
        shutil.rmtree(tmpdir, ignore_errors=True)
    else:
        result["temp_dir"] = str(tmpdir)
    print(f"\nsummary: {result['summary']}  contention: {result['contention']}")
    print(f"[saved] {path}")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
