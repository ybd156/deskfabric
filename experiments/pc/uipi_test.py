"""UIPI (User Interface Privilege Isolation) boundary test for the PC Agent.

Question: when the PC Agent runs at **medium** integrity (the normal non-elevated
case: Explorer launch, autostart) and the foreground window belongs to an
**elevated / high** integrity process (e.g. Task Manager, regedit, an elevated
terminal), what does SendInput deliver?

Expected Windows behaviour (UIPI):
  * medium-IL sender  -> high-IL foreground window : input is BLOCKED
    (SendInput still returns success; the events are silently discarded by the
    kernel's UIPI filter, so a host MUST NOT rely on the return value).
  * high-IL sender    -> high-IL foreground window : input is DELIVERED.
  * medium-IL sender  -> medium-IL foreground window: input is DELIVERED
    (control: proves the medium sender itself works).

How the test obtains a real medium-IL process while the orchestrator is
elevated:  `schtasks /create ... /rl limited` + `/run` (verified in this spike
to yield integrity RID 0x2000, S-1-16-8192, non-elevated) — see docs/spikes/pc.md.
A medium process cannot create its own UAC secure desktop and the test never
locks the session, so those limits are covered by probe_limits.py + docs.

Roles (normally only the coordinator is invoked):
  python uipi_test.py                                  coordinator: full 4-step experiment
  python uipi_test.py --role self --job DIR            medium-IL self-test (DIR/selftest.json)
  python uipi_test.py --role send --job DIR            medium-IL sender    (DIR/send_args.json -> DIR/send.json)
(legacy explicit paths: --role medium-selftest --out FILE ; --role medium-send --args FILE --out FILE)

The coordinator launches the two medium roles through Task Scheduler with
`--role <key> --job <dir>` only: schtasks /tr is ANSI-encoded (non-ASCII
workspace paths break) and is capped at 261 characters (silently truncates),
so the command line is kept <= 240 chars and every path is passed in files.

The coordinator launches the two medium roles through Task Scheduler, so the
target window is driven only by real cross-process SendInput calls. Results are
written to results/uipi_test.json.
"""
from __future__ import annotations

import argparse
import ctypes
import json
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import traceback
from ctypes import wintypes as wt
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import common  # noqa: E402
import sat_input as sats  # noqa: E402
from probe_limits import is_admin  # noqa: E402

HERE = Path(__file__).resolve().parent
GA_ROOT = 2
SW_RESTORE = 9
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
TOKEN_QUERY = 0x8
TOKEN_INTEGRITY_LEVEL = 25

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)

user32.GetForegroundWindow.restype = wt.HWND
user32.GetAncestor.argtypes = [wt.HWND, wt.UINT]
user32.GetAncestor.restype = wt.HWND
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetWindowThreadProcessId.restype = wt.DWORD
user32.ShowWindow.argtypes = [wt.HWND, ctypes.c_int]
user32.SetForegroundWindow.argtypes = [wt.HWND]
user32.SetForegroundWindow.restype = wt.BOOL
user32.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.restype = ctypes.c_int
kernel32.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
kernel32.OpenProcess.restype = wt.HANDLE
kernel32.CloseHandle.argtypes = [wt.HANDLE]
kernel32.ProcessIdToSessionId.argtypes = [wt.DWORD, ctypes.POINTER(wt.DWORD)]
kernel32.ProcessIdToSessionId.restype = wt.BOOL
advapi32.OpenProcessToken.argtypes = [wt.HANDLE, wt.DWORD, ctypes.POINTER(wt.HANDLE)]
advapi32.OpenProcessToken.restype = wt.BOOL
advapi32.GetTokenInformation.argtypes = [wt.HANDLE, ctypes.c_int, ctypes.c_void_p, wt.DWORD,
                                         ctypes.POINTER(wt.DWORD)]
advapi32.GetTokenInformation.restype = wt.BOOL

_RID_NAMES = {0x0000: "Untrusted", 0x1000: "Low", 0x2000: "Medium", 0x2100: "MediumPlus",
              0x3000: "High", 0x4000: "System", 0x5000: "ProtectedProcess"}


def integrity_of_pid(pid: int) -> dict:
    """Integrity level of another process (for the foreground window owner)."""
    h = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, int(pid))
    if not h:
        return {"pid": int(pid), "error": f"OpenProcess failed err={ctypes.get_last_error()}"}
    try:
        tok = wt.HANDLE()
        if not advapi32.OpenProcessToken(h, TOKEN_QUERY, ctypes.byref(tok)):
            return {"pid": int(pid), "error": f"OpenProcessToken failed err={ctypes.get_last_error()}"}
        try:
            size = wt.DWORD(0)
            advapi32.GetTokenInformation(tok, TOKEN_INTEGRITY_LEVEL, None, 0, ctypes.byref(size))
            if not size.value:
                return {"pid": int(pid), "error": f"GetTokenInformation size failed err={ctypes.get_last_error()}"}
            buf = ctypes.create_string_buffer(size.value)
            if not advapi32.GetTokenInformation(tok, TOKEN_INTEGRITY_LEVEL, buf, size, ctypes.byref(size)):
                return {"pid": int(pid), "error": f"GetTokenInformation failed err={ctypes.get_last_error()}"}
            # TOKEN_MANDATORY_LABEL = { PSID Sid; DWORD Attributes; } — the SID is
            # referenced by pointer, not inlined: dereference it before decoding.
            sid_ptr = ctypes.c_void_p.from_buffer(buf).value
            if not sid_ptr:
                return {"pid": int(pid), "error": "TOKEN_MANDATORY_LABEL.Sid is NULL"}
            hdr = ctypes.string_at(sid_ptr, 8)
            count = hdr[1]  # SID sub-authority count
            rid = int.from_bytes(ctypes.string_at(sid_ptr + 8 + 4 * (count - 1), 4), "little")
            return {"pid": int(pid), "rid": hex(rid), "name": _RID_NAMES.get(rid, hex(rid))}
        finally:
            kernel32.CloseHandle(tok)
    finally:
        kernel32.CloseHandle(h)


def pid_session(pid: int) -> int | None:
    sid = wt.DWORD(0)
    if kernel32.ProcessIdToSessionId(int(pid), ctypes.byref(sid)):
        return int(sid.value)
    return None


def fg_info() -> dict:
    h = user32.GetForegroundWindow()
    root = user32.GetAncestor(h, GA_ROOT) if h else None
    pid = wt.DWORD(0)
    if h:
        user32.GetWindowThreadProcessId(h, ctypes.byref(pid))
    title = ctypes.create_unicode_buffer(256)
    if h:
        user32.GetWindowTextW(h, title, 256)
    return {"hwnd": int(h or 0), "root": int(root or 0), "pid": int(pid.value),
            "title": title.value[:80]}


def fg_root() -> int:
    h = user32.GetForegroundWindow()
    return int(user32.GetAncestor(h, GA_ROOT) or 0) if h else 0


def wait_until(pred, timeout: float, interval: float = 0.02):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        v = pred()
        if v:
            return v
        time.sleep(interval)
    return pred()


def ensure_foreground(hwnd: int, timeout: float = 1.0) -> bool:
    if fg_root() == hwnd:
        return True
    user32.ShowWindow(hwnd, SW_RESTORE)
    user32.SetForegroundWindow(hwnd)
    if wait_until(lambda: fg_root() == hwnd, timeout):
        return True
    sats.key_press_vk("alt")  # alt tap unlocks SetForegroundWindow for the caller
    user32.SetForegroundWindow(hwnd)
    return bool(wait_until(lambda: fg_root() == hwnd, timeout))


def write_json_atomic(path: Path, obj: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=2), encoding="utf-8")
    os.replace(tmp, path)


def shared_dir(prefix: str) -> Path:
    """Temp dir that inherits %TEMP%'s ACLs (user Z: full control).

    tempfile.mkdtemp() is NOT usable here: it creates the directory with a
    restrictive DACL (SYSTEM / Administrators / OWNER RIGHTS only), so the
    medium-IL scheduled task (running as user Z, non-elevated) gets
    ERROR_FILE_NOT_FOUND / access denied when reading the script copy or
    writing its result there. os.makedirs under %TEMP% inherits the normal
    ACL and works for both the elevated coordinator and the medium task.
    """
    # Keep names short: schtasks /tr is limited to 261 characters, and the
    # task command line embeds both the script dir and this job dir.
    d = Path(tempfile.gettempdir()) / f"{prefix}{os.getpid()}_{secrets.token_hex(2)}"
    d.mkdir(parents=True, exist_ok=True)
    return d


def read_events(log_path: Path) -> list[dict]:
    if not log_path.exists():
        return []
    out = []
    for line in log_path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            out.append(json.loads(line))
        except Exception:
            pass
    return out


def summarize_events(events: list[dict]) -> dict:
    counts: dict[str, int] = {}
    entry_values: list[str] = []
    for e in events:
        t = e.get("type", "?")
        counts[t] = counts.get(t, 0) + 1
        if t == "entry":
            v = e.get("value")
            if v is not None and (not entry_values or entry_values[-1] != v):
                entry_values.append(v)
    return {"counts": counts, "entry_values": entry_values,
            "final_entry": entry_values[-1] if entry_values else ""}


def _target_cmd(x: int, y: int, w: int, h: int, log: Path, ready: Path) -> list[str]:
    return [sys.executable, str(HERE / "target_window.py"),
            "--x", str(x), "--y", str(y), "--w", str(w), "--h", str(h),
            "--log", str(log), "--ready", str(ready)]


# --------------------------------------------------------------------------- #
# medium-integrity roles (executed through Task Scheduler, /rl limited)
# --------------------------------------------------------------------------- #
def medium_selftest(out_path: Path) -> int:
    """Medium-IL process drives its own medium-IL target with SendInput."""
    # Without this the whole medium process is DPI-unaware (Tk geometry,
    # GetSystemMetrics virtual screen and GetCursorPos are all scaled by 150%).
    common.enable_dpi_awareness()
    res: dict = {"role": "medium-selftest", "ok": False}
    proc = None
    tmpdir = shared_dir("t4s_")
    orig_cursor = sats.get_cursor_pos()
    try:
        res.update(integrity=common.integrity_level(), admin=is_admin(),
                   session_id=pid_session(os.getpid()),
                   desktop=common.input_desktop_info())
        log = tmpdir / "events.jsonl"
        ready = tmpdir / "ready.json"
        proc = subprocess.Popen(_target_cmd(1660, 980, 760, 460, log, ready), cwd=str(HERE),
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        info = wait_until(lambda: json.loads(ready.read_text(encoding="utf-8"))
                          if ready.exists() else None, timeout=20.0)
        if not info:
            res["error"] = "target window did not become ready"
            return _finish_role(out_path, res)
        res["ready"] = info
        res["awareness"] = common.current_awareness()
        res["virtual_screen"] = common.virtual_screen_rect()
        hwnd = int(info["hwnd"])
        ecx, ecy = info["entry_center"]
        res["foreground_ok"] = ensure_foreground(hwnd, timeout=2.0)
        res["fg"] = fg_info()
        if not res["foreground_ok"]:
            res["error"] = "could not bring own target to foreground"
            return _finish_role(out_path, res)
        move_ok = False
        cursor_at_entry = sats.get_cursor_pos()
        for _ in range(8):
            sats.mouse_move_absolute(ecx, ecy)
            time.sleep(0.03)
            cursor_at_entry = sats.get_cursor_pos()
            if max(abs(cursor_at_entry[0] - ecx), abs(cursor_at_entry[1] - ecy)) <= 1:
                move_ok = True
                break
            time.sleep(0.02)
        res["move_ok"] = move_ok
        sats.mouse_click("left", hold_ms=20)
        time.sleep(0.08)
        text = "uipi-medium-selftest"
        sats.send_text(text, batch=True)
        # Tk reports two <KeyPress> per injected unicode char, so only the
        # entry value is a reliable completion signal.
        wait_until(lambda: summarize_events(read_events(log))["final_entry"] == text, timeout=2.5)
        ev = summarize_events(read_events(log))
        res.update(cursor_at_entry=list(cursor_at_entry), expected_text=text, events=ev,
                   received_text=ev["final_entry"],
                   ok=bool(move_ok and ev["final_entry"] == text and ev["counts"].get("btn-down", 0) >= 1))
        return _finish_role(out_path, res)
    except Exception:
        res["error"] = traceback.format_exc()
        return _finish_role(out_path, res)
    finally:
        if proc is not None:
            try:
                proc.kill()
            except Exception:
                pass
        try:
            sats.set_cursor_pos(*orig_cursor)
        except Exception:
            pass
        shutil.rmtree(tmpdir, ignore_errors=True)


def medium_send(args_path: Path, out_path: Path) -> int:
    """Medium-IL process injects into a window owned by the (elevated) coordinator."""
    common.enable_dpi_awareness()
    res: dict = {"role": "medium-send", "sent": False}
    try:
        args = json.loads(args_path.read_text(encoding="utf-8"))
        time.sleep(max(0, int(args.get("delay_ms", 1200))) / 1000.0)
        res.update(integrity=common.integrity_level(), admin=is_admin(),
                   session_id=pid_session(os.getpid()),
                   desktop=common.input_desktop_info(),
                   expected_hwnd=int(args["hwnd"]), expected_text=args["text"])
        fg = fg_info()
        res["fg"] = fg
        res["fg_integrity"] = integrity_of_pid(fg["pid"]) if fg["pid"] else None
        res["foreground_ok"] = fg["root"] == int(args["hwnd"])
        x, y = int(args["x"]), int(args["y"])
        # The coordinator pre-positions the cursor on the target's entry before
        # launching this task (a medium process may not be able to move the
        # cursor at all while a high-IL window is in the foreground -> that is
        # itself recorded below as a diagnostic).
        res["target_point"] = [x, y]

        def on_target() -> bool:
            p = sats.get_cursor_pos()
            return max(abs(p[0] - x), abs(p[1] - y)) <= 2

        # Cursor is a shared resource (the live desktop user can move it at any
        # moment), so try to place it ourselves right before clicking:
        #  1. SendInput absolute move (works medium->medium in the selftest);
        #  2. SetCursorPos (a medium process may be denied this).
        # The click is only injected if the cursor is verifiably on the target
        # entry *after* positioning, so a block can never hit another window.
        res["cursor_before"] = list(sats.get_cursor_pos())
        res["on_target_at_start"] = on_target()
        moves: dict = {}
        if not res["on_target_at_start"]:
            for name, fn in (("sendinput_absolute", sats.mouse_move_absolute),
                             ("set_cursor_pos", sats.set_cursor_pos)):
                attempt = {"tries": 0, "ok": False, "cursor": None}
                for _ in range(12):
                    attempt["tries"] += 1
                    fn(x, y)
                    time.sleep(0.02)
                    attempt["cursor"] = list(sats.get_cursor_pos())
                    if on_target():
                        attempt["ok"] = True
                        break
                moves[name] = attempt
                if attempt["ok"]:
                    break
        res["move_methods"] = moves
        res["cursor_on_target"] = on_target()
        res["sent_mouse"] = False
        res["sent_text"] = False
        if not res["foreground_ok"]:
            res["error"] = "foreground window is not the expected target; not sending"
            return _finish_role(out_path, res)
        if res["cursor_on_target"]:
            sats.mouse_click("left", hold_ms=20)
            res["sent_mouse"] = True
            time.sleep(0.06)
        else:
            # Mouse cannot be aimed at the elevated window from medium IL;
            # still exercise the cursor-independent keyboard channel.
            res["cursor_after_fail"] = list(sats.get_cursor_pos())
        sats.send_text(args["text"], batch=True)
        res["sent_text"] = True
        res["sent"] = True
        return _finish_role(out_path, res)
    except Exception:
        res["error"] = traceback.format_exc()
        return _finish_role(out_path, res)


def _finish_role(out_path: Path, res: dict) -> int:
    write_json_atomic(out_path, res)
    return 0


# --------------------------------------------------------------------------- #
# coordinator (elevated)
# --------------------------------------------------------------------------- #
def _pythonw() -> str:
    exe = Path(sys.executable).with_name("pythonw.exe")
    return str(exe if exe.exists() else Path(sys.executable))


def _schtasks(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["schtasks", *args], capture_output=True, text=True,
                          encoding="utf-8", errors="replace")


def run_medium_task(role_key: str, job_dir: Path, out_path: Path, script_dir: Path,
                    timeout: float = 30.0) -> dict:
    """Create + run a /rl limited one-shot task and wait for its result file.

    Two hard schtasks.exe limits are handled here (both verified the hard way):
      * /tr is stored through the ANSI/OEM code page, so a non-ASCII workspace
        path (D:\\Documents\\远程桌面) is mangled -> the scripts are copied to an
        ASCII temp dir (script_dir) and run from there.
      * /tr is limited to 261 characters and silently truncates near the limit
        (observed: 260-char command exits 0 without writing its result file,
        234 chars works) -> the task gets only `--role <key> --job <dir>` and
        reads/writes its files inside job_dir; the built command must stay
        <= 240 chars.
    """
    task = f"RDPcUipi{role_key}{os.getpid()}"
    tr = f'"{_pythonw()}" "{script_dir / "uipi_test.py"}" --role {role_key} --job "{job_dir}"'
    if len(tr) > 240:
        raise RuntimeError(f"schtasks /tr too long ({len(tr)} > 240 chars): {tr}")
    rec: dict = {"task_name": task, "tr": tr, "tr_len": len(tr), "out": None,
                 "elapsed_s": None, "schtasks": {}}
    t0 = time.monotonic()
    cr = _schtasks("/create", "/tn", task, "/tr", tr, "/sc", "once", "/st", "23:59",
                   "/rl", "limited", "/f")
    rec["schtasks"]["create"] = {"rc": cr.returncode, "out": (cr.stdout + cr.stderr).strip()[:400]}
    if out_path.exists():
        out_path.unlink()
    if cr.returncode == 0:
        rn = _schtasks("/run", "/tn", task)
        rec["schtasks"]["run"] = {"rc": rn.returncode, "out": (rn.stdout + rn.stderr).strip()[:400]}
        got = wait_until(lambda: out_path.exists() and out_path.stat().st_size > 0, timeout=timeout, interval=0.1)
        rec["out"] = json.loads(out_path.read_text(encoding="utf-8")) if got else None
        if not got:
            # diagnostics: task status + last result (e.g. 0x2 = ERROR_FILE_NOT_FOUND)
            q = subprocess.run(["schtasks", "/query", "/tn", task, "/v", "/fo", "list"],
                               capture_output=True, text=True, encoding="mbcs", errors="replace")
            rec["task_query"] = [ln.strip() for ln in q.stdout.splitlines()
                                 if any(k in ln for k in ("Status:", "Last Result:", "Task To Run:"))]
    rec["elapsed_s"] = round(time.monotonic() - t0, 2)
    dl = _schtasks("/delete", "/tn", task, "/f")
    rec["schtasks"]["delete"] = {"rc": dl.returncode}
    return rec


def coordinator(args: argparse.Namespace) -> int:
    common.enable_dpi_awareness()
    orig_cursor = sats.get_cursor_pos()
    tmp = shared_dir("t4j_")
    res: dict = {
        "started_at": common.utc_now(),
        "coordinator": {"pid": os.getpid(), "integrity": common.integrity_level(),
                        "admin": is_admin(), "session_id": pid_session(os.getpid()),
                        "desktop": common.input_desktop_info()},
        "original_cursor": list(orig_cursor),
        "steps": {},
        "verdict": {},
    }
    steps = res["steps"]
    verdict = res["verdict"]
    proc = None
    # ASCII-path copy of experiments/pc for Task Scheduler /tr (see run_medium_task)
    ascii_dir = shared_dir("t4a_")
    for f in HERE.glob("*.py"):
        shutil.copy2(f, ascii_dir / f.name)
    res["task_script_dir"] = str(ascii_dir)
    try:
        # ---- step 1: control - medium IL -> medium IL ---------------------
        print("[1/4] medium-IL self-test via scheduled task ...")
        self_out = tmp / "selftest.json"
        r1 = run_medium_task("self", tmp, self_out, ascii_dir)
        steps["medium_selftest"] = r1
        v1 = bool((r1.get("out") or {}).get("ok"))
        verdict["medium_to_medium_delivered"] = v1
        print(f"      -> ok={v1} integrity={(r1.get('out') or {}).get('integrity', {}).get('name')} "
              f"session={(r1.get('out') or {}).get('session_id')} elapsed={r1['elapsed_s']}s")

        # ---- step 2: elevated target window (child of coordinator) --------
        print("[2/4] starting elevated target window ...")
        log = tmp / "elev_events.jsonl"
        ready = tmp / "elev_ready.json"
        proc = subprocess.Popen(_target_cmd(1660, 980, 760, 460, log, ready), cwd=str(HERE),
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        info = wait_until(lambda: json.loads(ready.read_text(encoding="utf-8"))
                          if ready.exists() else None, timeout=20.0)
        if not info:
            res["error"] = "elevated target window did not become ready"
            return _coord_finish(res, proc, tmp, orig_cursor, ascii_dir)
        hwnd = int(info["hwnd"])
        ecx, ecy = info["entry_center"]
        tgt_int = integrity_of_pid(proc.pid)
        steps["elevated_target"] = {"pid": proc.pid, "hwnd": hwnd, "entry_center": [ecx, ecy],
                                    "integrity": tgt_int, "session_id": pid_session(proc.pid),
                                    "ready": info}
        fg_ok = ensure_foreground(hwnd, timeout=2.0)
        steps["elevated_target"]["foreground_ok"] = fg_ok
        print(f"      -> target pid={proc.pid} integrity={tgt_int.get('name')} hwnd={hwnd} fg_ok={fg_ok}")
        if not fg_ok:
            res["error"] = "could not foreground elevated target"
            return _coord_finish(res, proc, tmp, orig_cursor, ascii_dir)

        # ---- step 3: medium IL -> elevated foreground window --------------
        print("[3/4] medium-IL SendInput against elevated target ...")
        text_med = "uipi-medium-probe"
        send_args = tmp / "send_args.json"
        write_json_atomic(send_args, {"hwnd": hwnd, "x": ecx, "y": ecy, "text": text_med, "delay_ms": 1500})
        send_out = tmp / "send.json"
        ensure_foreground(hwnd, timeout=1.0)
        # Pre-position the cursor on the target entry from the elevated
        # coordinator: the medium sender may be unable to move the cursor
        # while a high-IL window is foreground (recorded as a diagnostic).
        cur_ok = False
        cur_now = None
        for _ in range(10):
            sats.set_cursor_pos(ecx, ecy)
            time.sleep(0.03)
            cur_now = sats.get_cursor_pos()
            if max(abs(cur_now[0] - ecx), abs(cur_now[1] - ecy)) <= 1:
                cur_ok = True
                break
            time.sleep(0.02)
        steps["cursor_before_medium_send"] = {"ok": cur_ok, "cursor": list(cur_now or (0, 0)),
                                              "target_point": [ecx, ecy]}
        r3 = run_medium_task("send", tmp, send_out, ascii_dir)
        steps["medium_send"] = r3
        time.sleep(0.6)  # let any (expected: zero) events settle
        med_sent = r3.get("out") or {}
        events_medium = read_events(log)
        sum_medium = summarize_events(events_medium)
        steps["elevated_events_after_medium"] = sum_medium
        fg_after = fg_info()
        fg_after["integrity"] = integrity_of_pid(fg_after["pid"]) if fg_after["pid"] else None
        steps["foreground_after_medium"] = fg_after
        print(f"      -> sent={med_sent.get('sent')} fg_ok={med_sent.get('foreground_ok')} "
              f"events={sum_medium['counts']} entry={sum_medium['final_entry']!r}")

        # ---- step 4: control - high IL -> elevated foreground window ------
        print("[4/4] high-IL (coordinator) control SendInput -> same target ...")
        base = len(events_medium)
        ensure_foreground(hwnd, timeout=1.5)
        move_ok = False
        got_cursor = None
        for _ in range(8):
            sats.set_cursor_pos(ecx, ecy)
            time.sleep(0.03)
            got_cursor = sats.get_cursor_pos()
            if max(abs(got_cursor[0] - ecx), abs(got_cursor[1] - ecy)) <= 1:
                move_ok = True
                break
            time.sleep(0.02)
        text_ctl = "uipi-control-probe"
        sats.mouse_click("left", hold_ms=20)
        time.sleep(0.08)
        sats.send_text(text_ctl, batch=True)
        wait_until(lambda: summarize_events(read_events(log)[base:])["final_entry"] == text_ctl, timeout=1.5)
        events_control = read_events(log)[base:]
        sum_control = summarize_events(events_control)
        steps["control_high_to_high"] = {"move_ok": move_ok, "cursor": list(got_cursor or (0, 0)),
                                         "expected_text": text_ctl, "events": sum_control}
        print(f"      -> move_ok={move_ok} events={sum_control['counts']} entry={sum_control['final_entry']!r}")

        # ---- verdict ------------------------------------------------------
        medium_ok = bool(med_sent.get("foreground_ok")) and bool(med_sent.get("sent")) \
            and fg_after.get("root") == hwnd
        mouse_targeted = bool(med_sent.get("sent_mouse"))
        blocked = sum_medium["counts"].get("btn-down", 0) == 0 and \
            sum_medium["counts"].get("key-down", 0) == 0 and \
            sum_medium["final_entry"] == ""
        control_ok = bool(move_ok) and sum_control["counts"].get("btn-down", 0) >= 1 and \
            sum_control["final_entry"] == text_ctl
        verdict.update({
            "medium_to_elevated_attempted": medium_ok,
            "medium_to_elevated_blocked": bool(medium_ok and blocked),
            "medium_to_elevated_received": sum_medium,
            "medium_mouse_targeted": mouse_targeted,
            "medium_move_methods": med_sent.get("move_methods"),
            "high_to_elevated_control_ok": control_ok,
            "medium_to_medium_delivered": v1,
            "conclusion": None,
        })
        if not medium_ok or not control_ok or not v1:
            verdict["conclusion"] = "inconclusive (a control step failed; see steps)"
        elif blocked:
            verdict["conclusion"] = "UIPI blocks medium-IL SendInput into a high-IL foreground window; " \
                                    "high-IL control delivered; medium->medium control delivered" + \
                                    ("" if mouse_targeted else
                                     "; medium-IL could not place the cursor on the elevated window")
        else:
            verdict["conclusion"] = "UNEXPECTED: medium-IL input reached the high-IL foreground window"
        return _coord_finish(res, proc, tmp, orig_cursor, ascii_dir)
    except Exception:
        res["error"] = traceback.format_exc()
        return _coord_finish(res, proc, tmp, orig_cursor, ascii_dir)


def _coord_finish(res: dict, proc, tmp: Path, orig_cursor, ascii_dir: Path | None = None) -> int:
    if proc is not None:
        try:
            proc.kill()
            proc.wait(timeout=3)
        except Exception:
            pass
    try:
        sats.set_cursor_pos(*orig_cursor)
    except Exception:
        pass
    res["finished_at"] = common.utc_now()
    path = common.save_result("uipi_test", res)
    v = res.get("verdict", {})
    print(json.dumps(v, ensure_ascii=False, indent=2))
    if res.get("error"):
        print("[error]", res["error"])
    print(f"[saved] {path}")
    shutil.rmtree(tmp, ignore_errors=True)
    if ascii_dir is not None:
        shutil.rmtree(ascii_dir, ignore_errors=True)
    return 0 if v.get("conclusion") and not str(v.get("conclusion")).startswith("inconclusive") else 1


def main() -> int:
    common.ensure_utf8_stdio()
    ap = argparse.ArgumentParser(description="UIPI boundary test for the PC Agent")
    ap.add_argument("--role", choices=["coordinator", "self", "send", "medium-selftest", "medium-send"],
                    default="coordinator",
                    help="coordinator (default) | self = medium-IL self-test | send = medium-IL sender")
    ap.add_argument("--job", default=None,
                    help="job dir shared with the coordinator (self: out=selftest.json; "
                         "send: in=send_args.json, out=send.json)")
    ap.add_argument("--out", default=None, help="explicit role result path (overrides --job)")
    ap.add_argument("--args", default=None, help="explicit medium-send args JSON path (overrides --job)")
    a = ap.parse_args()
    if a.role in ("self", "medium-selftest"):
        out = Path(a.out) if a.out else Path(a.job) / "selftest.json"
        return medium_selftest(out)
    if a.role in ("send", "medium-send"):
        args_path = Path(a.args) if a.args else Path(a.job) / "send_args.json"
        out = Path(a.out) if a.out else Path(a.job) / "send.json"
        return medium_send(args_path, out)
    return coordinator(a)


if __name__ == "__main__":
    sys.exit(main())
