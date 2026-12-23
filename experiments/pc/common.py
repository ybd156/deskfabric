"""Shared Windows probe helpers for the PC Agent spike (t4).

Pure ctypes + stdlib, so it runs with the bundled Python 3.12 on Windows
without extra dependencies.  Import from the other scripts in this folder:

    from common import (
        enable_dpi_awareness, dpi_awareness_report, enumerate_monitors,
        virtual_screen_rect, input_desktop_info, session_info,
        integrity_level, save_result, utc_now,
    )
"""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import json
import os
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
RESULTS_DIR = HERE / "results"

user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
try:
    shcore = ctypes.WinDLL("shcore", use_last_error=True)
except OSError:  # pragma: no cover
    shcore = None

# --- Win32 constants -------------------------------------------------------

DPI_AWARENESS_CONTEXT_UNAWARE = ctypes.c_void_p(-1 & 0xFFFFFFFFFFFFFFFF)
DPI_AWARENESS_CONTEXT_SYSTEM_AWARE = ctypes.c_void_p(-2 & 0xFFFFFFFFFFFFFFFF)
DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE = ctypes.c_void_p(-3 & 0xFFFFFFFFFFFFFFFF)
DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = ctypes.c_void_p(-4 & 0xFFFFFFFFFFFFFFFF)

SM_XVIRTUALSCREEN = 76
SM_YVIRTUALSCREEN = 77
SM_CXVIRTUALSCREEN = 78
SM_CYVIRTUALSCREEN = 79
SM_CMONITORS = 80
SM_REMOTESESSION = 0x1000

MDT_EFFECTIVE_DPI = 0

WTS_CURRENT_SESSION = 0xFFFFFFFF
WTS_CONNECTSTATE_CLASS = 1  # WTSConnectState

UOI_NAME = 2

DESKTOP_READOBJECTS = 0x0001
DESKTOP_SWITCHDESKTOP = 0x0100

PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
TOKEN_QUERY = 0x0008
TokenIntegrityLevel = 25

SPI_GETSCREENSAVERRUNNING = 0x0072

# --- ctypes prototypes -----------------------------------------------------

user32.GetSystemMetrics.argtypes = [ctypes.c_int]
user32.GetSystemMetrics.restype = ctypes.c_int
user32.GetThreadDpiAwarenessContext.argtypes = []
user32.GetThreadDpiAwarenessContext.restype = ctypes.c_void_p
user32.GetAwarenessFromDpiAwarenessContext.argtypes = [ctypes.c_void_p]
user32.GetAwarenessFromDpiAwarenessContext.restype = ctypes.c_int
user32.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]
user32.SetProcessDpiAwarenessContext.restype = wt.BOOL
user32.OpenInputDesktop.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
user32.OpenInputDesktop.restype = wt.HANDLE
user32.CloseDesktop.argtypes = [wt.HANDLE]
user32.CloseDesktop.restype = wt.BOOL
user32.GetThreadDesktop.argtypes = [wt.DWORD]
user32.GetThreadDesktop.restype = wt.HANDLE
user32.GetUserObjectInformationW.argtypes = [
    wt.HANDLE, ctypes.c_int, ctypes.c_void_p, wt.DWORD, ctypes.POINTER(wt.DWORD)]
user32.GetUserObjectInformationW.restype = wt.BOOL
user32.GetForegroundWindow.argtypes = []
user32.GetForegroundWindow.restype = wt.HWND
user32.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.restype = ctypes.c_int
user32.GetClassNameW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetClassNameW.restype = ctypes.c_int
user32.IsWindowVisible.argtypes = [wt.HWND]
user32.IsWindowVisible.restype = wt.BOOL
user32.MonitorFromPoint.argtypes = [wt.POINT, wt.DWORD]
user32.MonitorFromPoint.restype = wt.HANDLE
user32.GetCursorPos.argtypes = [ctypes.POINTER(wt.POINT)]
user32.GetCursorPos.restype = wt.BOOL


class MONITORINFOEXW(ctypes.Structure):
    _fields_ = [
        ("cbSize", wt.DWORD),
        ("rcMonitor", wt.RECT),
        ("rcWork", wt.RECT),
        ("dwFlags", wt.DWORD),
        ("szDevice", wt.WCHAR * 32),
    ]


MONITORENUMPROC = ctypes.WINFUNCTYPE(
    wt.BOOL, wt.HANDLE, wt.HDC, ctypes.POINTER(wt.RECT), ctypes.c_void_p)

user32.EnumDisplayMonitors.argtypes = [
    wt.HDC, ctypes.POINTER(wt.RECT), MONITORENUMPROC, ctypes.c_void_p]
user32.EnumDisplayMonitors.restype = wt.BOOL
user32.GetMonitorInfoW.argtypes = [wt.HANDLE, ctypes.POINTER(MONITORINFOEXW)]
user32.GetMonitorInfoW.restype = wt.BOOL

if shcore is not None:
    shcore.GetDpiForMonitor.argtypes = [
        wt.HANDLE, ctypes.c_int, ctypes.POINTER(wt.UINT), ctypes.POINTER(wt.UINT)]
    shcore.GetDpiForMonitor.restype = ctypes.c_long
    shcore.GetScaleFactorForMonitor.argtypes = [wt.HANDLE, ctypes.POINTER(wt.UINT)]
    shcore.GetScaleFactorForMonitor.restype = ctypes.c_long

try:
    user32.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]
except Exception:  # pragma: no cover
    pass


def utc_now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def ensure_utf8_stdio() -> None:
    """Keep Chinese output readable in Windows consoles / redirected logs."""
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass


# --- DPI awareness ---------------------------------------------------------

_AWARENESS_NAMES = {
    0: "unaware",
    1: "system-aware",
    2: "per-monitor-aware",
}


def current_awareness() -> dict:
    """Describe the calling thread's current DPI awareness."""
    ctx = user32.GetThreadDpiAwarenessContext()
    try:
        aw = user32.GetAwarenessFromDpiAwarenessContext(ctypes.c_void_p(ctx))
    except Exception:
        aw = -1
    return {
        "context_handle": f"0x{ctx:x}" if ctx else None,
        "awareness": aw,
        "awareness_name": _AWARENESS_NAMES.get(aw, f"unknown({aw})"),
    }


def enable_dpi_awareness() -> dict:
    """Call SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) once.

    Returns before/after awareness so callers can prove the call worked.
    On Python 3.12 / Windows 10 19045 this succeeds only if no earlier call
    (e.g. Pillow ImageGrab's implicit SetProcessDPIAware) already pinned the
    process awareness.
    """
    before = current_awareness()
    ctx_arg = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
    ctypes.set_last_error(0)
    ok = bool(user32.SetProcessDpiAwarenessContext(ctx_arg))
    err = ctypes.get_last_error()
    after = current_awareness()
    return {
        "call": "SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)",
        "succeeded": ok,
        "last_error": err,
        "before": before,
        "after": after,
    }


def dpi_awareness_report() -> dict:
    return current_awareness()


# --- Screen / monitors -----------------------------------------------------

def virtual_screen_rect() -> dict:
    """Virtual screen rectangle in the caller's coordinate space.

    DPI-unaware callers get the 96-DPI virtualized rectangle (e.g.
    1707x1067 on a 2560x1600 @150% display); per-monitor-aware callers get
    physical pixels.
    """
    return {
        "left": user32.GetSystemMetrics(SM_XVIRTUALSCREEN),
        "top": user32.GetSystemMetrics(SM_YVIRTUALSCREEN),
        "width": user32.GetSystemMetrics(SM_CXVIRTUALSCREEN),
        "height": user32.GetSystemMetrics(SM_CYVIRTUALSCREEN),
        "monitor_count": user32.GetSystemMetrics(SM_CMONITORS),
        "remote_session": bool(user32.GetSystemMetrics(SM_REMOTESESSION)),
    }


def _rect_tuple(rc: wt.RECT) -> tuple[int, int, int, int]:
    return (rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top)


def enumerate_monitors() -> list[dict]:
    """Enumerate monitors with rects + effective DPI/scale (physical if aware)."""
    monitors: list[dict] = []

    def _cb(hmon, hdc, lprc, data):  # noqa: ANN001
        mi = MONITORINFOEXW()
        mi.cbSize = ctypes.sizeof(MONITORINFOEXW)
        if not user32.GetMonitorInfoW(hmon, ctypes.byref(mi)):
            return 1
        entry: dict[str, Any] = {
            "device": mi.szDevice,
            "primary": bool(mi.dwFlags & 1),
            "rect": _rect_tuple(mi.rcMonitor),
            "work": _rect_tuple(mi.rcWork),
        }
        if shcore is not None:
            dx = wt.UINT()
            dy = wt.UINT()
            hr = shcore.GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, ctypes.byref(dx), ctypes.byref(dy))
            if hr == 0:
                entry["dpi_x"] = dx.value
                entry["dpi_y"] = dy.value
                entry["scale_percent"] = round(dx.value * 100 / 96)
            sf = wt.UINT()
            hr2 = shcore.GetScaleFactorForMonitor(hmon, ctypes.byref(sf))
            if hr2 == 0:
                entry["device_scale_factor"] = sf.value
        monitors.append(entry)
        return 1

    user32.EnumDisplayMonitors(0, None, MONITORENUMPROC(_cb), 0)
    return monitors


def dpi_for_point(x: int, y: int) -> int | None:
    """Effective DPI at a physical point via GetDpiForWindow-free fallback.

    Uses shcore.GetDpiForMonitor on the monitor containing the point.
    """
    if shcore is None:
        return None
    pt = wt.POINT(x, y)
    hmon = user32.MonitorFromPoint(pt, 2)  # MONITOR_DEFAULTTONEAREST
    if not hmon:
        return None
    dx, dy = wt.UINT(), wt.UINT()
    if shcore.GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, ctypes.byref(dx), ctypes.byref(dy)) == 0:
        return int(dx.value)
    return None


# --- Session / desktop / integrity ----------------------------------------

def _desktop_name(handle) -> str | None:  # noqa: ANN001
    buf = ctypes.create_unicode_buffer(256)
    needed = wt.DWORD(0)
    ok = user32.GetUserObjectInformationW(
        handle, UOI_NAME, buf, ctypes.sizeof(buf), ctypes.byref(needed))
    if not ok:
        return None
    return buf.value


def input_desktop_info() -> dict:
    """Name of the *input* desktop (Default normally, Winlogon when locked /
    on the UAC secure desktop) and of the desktop this thread is attached to.
    """
    info: dict[str, Any] = {}
    h_input = user32.OpenInputDesktop(0, False, DESKTOP_READOBJECTS | DESKTOP_SWITCHDESKTOP)
    if h_input:
        info["input_desktop"] = _desktop_name(h_input)
        user32.CloseDesktop(h_input)
        info["open_input_desktop_ok"] = True
    else:
        info["input_desktop"] = None
        info["open_input_desktop_ok"] = False
        info["open_input_desktop_error"] = ctypes.get_last_error()
    h_thread = user32.GetThreadDesktop(kernel32.GetCurrentThreadId())
    info["thread_desktop"] = _desktop_name(h_thread) if h_thread else None
    return info


class WTS_CONNECTSTATE_CLASS_STRUCT(ctypes.Structure):  # noqa: N801
    _fields_ = [("state", ctypes.c_int)]


def session_info() -> dict:
    """WTS session id and connect state for the calling process."""
    out: dict[str, Any] = {}
    pid = kernel32.GetCurrentProcessId()
    sid = wt.DWORD(0)
    if kernel32.ProcessIdToSessionId(pid, ctypes.byref(sid)):
        out["session_id"] = sid.value
    ws = ctypes.WinDLL("wtsapi32", use_last_error=True)
    ws.WTSQuerySessionInformationW.argtypes = [
        wt.HANDLE, wt.DWORD, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(wt.DWORD)]
    ws.WTSQuerySessionInformationW.restype = wt.BOOL
    ws.WTSFreeMemory.argtypes = [ctypes.c_void_p]

    buf = ctypes.c_void_p()
    n = wt.DWORD(0)
    # WTSConnectState = 8
    if ws.WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, 8, ctypes.byref(buf), ctypes.byref(n)):
        state = ctypes.cast(buf, ctypes.POINTER(ctypes.c_int)).contents.value
        ws.WTSFreeMemory(buf)
        state_names = {
            0: "Active", 1: "Connected", 2: "ConnectQuery", 3: "Shadow",
            4: "Disconnected", 5: "Idle", 6: "Listen", 7: "Reset", 8: "Down", 9: "Init",
        }
        out["connect_state"] = state
        out["connect_state_name"] = state_names.get(state, f"unknown({state})")
    # WTSClientProtocolType = 16 (0 console, 1 legacy RDP, 2 RDP)
    buf = ctypes.c_void_p()
    n = wt.DWORD(0)
    if ws.WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, 16, ctypes.byref(buf), ctypes.byref(n)):
        proto = ctypes.cast(buf, ctypes.POINTER(ctypes.c_ushort)).contents.value
        ws.WTSFreeMemory(buf)
        out["protocol_type"] = proto
        out["protocol_name"] = {0: "console", 1: "legacy-rdp", 2: "rdp"}.get(proto, str(proto))
    # WTSUserName = 5
    buf = ctypes.c_void_p()
    n = wt.DWORD(0)
    if ws.WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, 5, ctypes.byref(buf), ctypes.byref(n)):
        out["user"] = ctypes.wstring_at(buf)
        ws.WTSFreeMemory(buf)
    return out


def integrity_level() -> dict:
    """Integrity level of the current process token (Medium/High/System)."""
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    advapi32.GetTokenInformation.argtypes = [
        wt.HANDLE, ctypes.c_int, ctypes.c_void_p, wt.DWORD, ctypes.POINTER(wt.DWORD)]
    advapi32.GetTokenInformation.restype = wt.BOOL
    advapi32.OpenProcessToken.argtypes = [
        wt.HANDLE, wt.DWORD, ctypes.POINTER(wt.HANDLE)]
    advapi32.OpenProcessToken.restype = wt.BOOL
    advapi32.ConvertSidToStringSidW.argtypes = [ctypes.c_void_p, ctypes.POINTER(wt.LPWSTR)]
    advapi32.ConvertSidToStringSidW.restype = wt.BOOL
    kernel32.GetCurrentProcess.argtypes = []
    kernel32.GetCurrentProcess.restype = wt.HANDLE
    kernel32.CloseHandle.argtypes = [wt.HANDLE]
    kernel32.CloseHandle.restype = wt.BOOL
    kernel32.LocalFree.argtypes = [wt.HANDLE]
    kernel32.LocalFree.restype = wt.HANDLE
    h_token = wt.HANDLE()
    if not advapi32.OpenProcessToken(kernel32.GetCurrentProcess(), TOKEN_QUERY, ctypes.byref(h_token)):
        return {"error": ctypes.get_last_error()}
    size = wt.DWORD(0)
    advapi32.GetTokenInformation(h_token, TokenIntegrityLevel, None, 0, ctypes.byref(size))
    buf = ctypes.create_string_buffer(size.value + 8)
    rid = None
    sid_str = None
    if advapi32.GetTokenInformation(h_token, TokenIntegrityLevel, buf, size, ctypes.byref(size)):
        # TOKEN_MANDATORY_LABEL { SID_AND_ATTRIBUTES { PSID Sid; DWORD Attributes; } }
        psid = ctypes.cast(buf, ctypes.POINTER(ctypes.c_void_p)).contents.value
        if psid:
            advapi32.GetSidSubAuthorityCount.argtypes = [ctypes.c_void_p]
            advapi32.GetSidSubAuthorityCount.restype = ctypes.POINTER(ctypes.c_ubyte)
            advapi32.GetSidSubAuthority.argtypes = [ctypes.c_void_p, wt.DWORD]
            advapi32.GetSidSubAuthority.restype = ctypes.POINTER(wt.DWORD)
            cnt = advapi32.GetSidSubAuthorityCount(psid).contents.value
            rid = advapi32.GetSidSubAuthority(psid, cnt - 1).contents.value
            s = wt.LPWSTR()
            if advapi32.ConvertSidToStringSidW(psid, ctypes.byref(s)):
                sid_str = s.value
                kernel32.LocalFree(s)
    kernel32.CloseHandle(h_token)
    names = {
        0x0000: "Untrusted", 0x1000: "Low", 0x2000: "Medium",
        0x2100: "MediumPlus", 0x3000: "High", 0x4000: "System",
        0x5000: "ProtectedProcess",
    }
    return {
        "rid": f"0x{rid:x}" if rid is not None else None,
        "name": names.get(rid, f"unknown({rid})") if rid is not None else None,
        "sid": sid_str,
        "elevated": bool(ctypes.windll.shell32.IsUserAnAdmin()),
    }


def screen_saver_running() -> bool | None:
    running = wt.BOOL(0)
    ok = user32.SystemParametersInfoW(SPI_GETSCREENSAVERRUNNING, 0, ctypes.byref(running), 0)
    return bool(running.value) if ok else None


def foreground_window() -> dict:
    hwnd = user32.GetForegroundWindow()
    out: dict[str, Any] = {"hwnd": hwnd}
    if hwnd:
        title = ctypes.create_unicode_buffer(512)
        cls = ctypes.create_unicode_buffer(256)
        user32.GetWindowTextW(hwnd, title, 512)
        user32.GetClassNameW(hwnd, cls, 256)
        out["title"] = title.value
        out["class"] = cls.value
        out["visible"] = bool(user32.IsWindowVisible(hwnd))
    return out


def cursor_pos() -> tuple[int, int]:
    pt = wt.POINT()
    user32.GetCursorPos(ctypes.byref(pt))
    return (pt.x, pt.y)


# --- Result persistence ----------------------------------------------------

def save_result(name: str, payload: dict, out_dir: Path | None = None) -> Path:
    """Write results/<name>.json and echo the path."""
    target_dir = out_dir or RESULTS_DIR
    target_dir.mkdir(parents=True, exist_ok=True)
    path = target_dir / f"{name}.json"
    payload = dict(payload)
    payload.setdefault("_meta", {})
    payload["_meta"].update({
        "script": os.path.basename(sys.argv[0]) if sys.argv and sys.argv[0] else None,
        "timestamp_utc": utc_now(),
        "python": sys.version.split()[0],
        "platform": sys.platform,
    })
    path.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
    return path


def stats(values: list[float]) -> dict:
    """mean/min/p50/p95/max for a list of floats (already in target unit)."""
    if not values:
        return {"n": 0}
    s = sorted(values)
    n = len(s)

    def pct(p: float) -> float:
        idx = min(n - 1, max(0, int(round((n - 1) * p))))
        return s[idx]

    return {
        "n": n,
        "mean": round(sum(s) / n, 3),
        "min": round(s[0], 3),
        "p50": round(pct(0.50), 3),
        "p95": round(pct(0.95), 3),
        "max": round(s[-1], 3),
    }
