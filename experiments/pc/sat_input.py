"""SendInput wrapper (ctypes) for mouse + keyboard injection on Windows.

Mirrors what the Rust `windows` crate / `enigo` do: build INPUT structs and
call user32!SendInput.  All coordinates are physical screen pixels (the
caller must have enabled per-monitor DPI awareness first).

MOUSE:
    mouse_move_absolute(x, y)      absolute virtual-desktop move
    mouse_move_relative(dx, dy)    relative move (subject to pointer accel)
    mouse_button(button, down)     left/right/middle down or up
    mouse_click(button, hold_ms)   down + up
    mouse_wheel(delta)             vertical wheel, 120 = one notch
    mouse_hwheel(delta)            horizontal wheel

KEYBOARD:
    key_vk(vk, up=False)           virtual-key down/up (EXTENDEDKEY auto)
    key_press_vk(vk, hold_ms)      down + up
    key_combo(mods, vk)            e.g. key_combo(["ctrl"], "a")
    send_text(text)                KEYEVENTF_UNICODE, UTF-16 code units
    key_scancode(vk, up=False)     hardware scancode injection

Quirk kept on purpose: relative MOUSEEVENTF_MOVE goes through the Windows
pointer-ballistics ("Enhance pointer precision") filter, so dx/dy are NOT
guaranteed to equal the cursor delta; absolute moves are exact (<=1 px).
"""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import time

user32 = ctypes.WinDLL("user32", use_last_error=True)

ULONG_PTR = ctypes.c_size_t

INPUT_MOUSE = 0
INPUT_KEYBOARD = 1

MOUSEEVENTF_MOVE = 0x0001
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
MOUSEEVENTF_RIGHTDOWN = 0x0008
MOUSEEVENTF_RIGHTUP = 0x0010
MOUSEEVENTF_MIDDLEDOWN = 0x0020
MOUSEEVENTF_MIDDLEUP = 0x0040
MOUSEEVENTF_XDOWN = 0x0080
MOUSEEVENTF_XUP = 0x0100
MOUSEEVENTF_WHEEL = 0x0800
MOUSEEVENTF_HWHEEL = 0x1000
MOUSEEVENTF_ABSOLUTE = 0x8000
MOUSEEVENTF_VIRTUALDESK = 0x4000

KEYEVENTF_EXTENDEDKEY = 0x0001
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004
KEYEVENTF_SCANCODE = 0x0008

SM_XVIRTUALSCREEN = 76
SM_YVIRTUALSCREEN = 77
SM_CXVIRTUALSCREEN = 78
SM_CYVIRTUALSCREEN = 79

VK = {
    "back": 0x08, "tab": 0x09, "return": 0x0D, "enter": 0x0D, "shift": 0x10,
    "ctrl": 0x11, "alt": 0x12, "pause": 0x13, "capslock": 0x14, "esc": 0x1B,
    "space": 0x20, "pageup": 0x21, "pagedown": 0x22, "end": 0x23, "home": 0x24,
    "left": 0x25, "up": 0x26, "right": 0x27, "down": 0x28, "insert": 0x2D,
    "delete": 0x2E, "lwin": 0x5B, "rwin": 0x5C, "apps": 0x5D, "sleep": 0x5F,
}
for _c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789":
    VK[_c.lower()] = ord(_c)

_EXTENDED_VKS = {
    0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2D, 0x2E,
    0x5B, 0x5C, 0x5D, 0x6F, 0x90, 0xA3, 0xA5,
}

_BUTTON_FLAGS = {
    "left": (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    "right": (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    "middle": (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
}


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", wt.LONG),
        ("dy", wt.LONG),
        ("mouseData", wt.DWORD),
        ("dwFlags", wt.DWORD),
        ("time", wt.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wt.WORD),
        ("wScan", wt.WORD),
        ("dwFlags", wt.DWORD),
        ("time", wt.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class HARDWAREINPUT(ctypes.Structure):
    _fields_ = [("uMsg", wt.DWORD), ("wParamL", wt.WORD), ("wParamH", wt.WORD)]


class _INPUTUNION(ctypes.Union):
    _fields_ = [("mi", MOUSEINPUT), ("ki", KEYBDINPUT), ("hi", HARDWAREINPUT)]


class INPUT(ctypes.Structure):
    _anonymous_ = ("u",)
    _fields_ = [("type", wt.DWORD), ("u", _INPUTUNION)]


assert ctypes.sizeof(INPUT) == 40, "INPUT must be 40 bytes on x64"

user32.SendInput.argtypes = [wt.UINT, ctypes.POINTER(INPUT), ctypes.c_int]
user32.SendInput.restype = wt.UINT
user32.GetCursorPos.argtypes = [ctypes.POINTER(wt.POINT)]
user32.GetCursorPos.restype = wt.BOOL
user32.SetCursorPos.argtypes = [ctypes.c_int, ctypes.c_int]
user32.SetCursorPos.restype = wt.BOOL
user32.GetSystemMetrics.argtypes = [ctypes.c_int]
user32.GetSystemMetrics.restype = ctypes.c_int
user32.MapVirtualKeyW.argtypes = [wt.UINT, wt.UINT]
user32.MapVirtualKeyW.restype = wt.UINT


def _send(inputs: list[INPUT]) -> None:
    n = len(inputs)
    if n == 0:
        return
    arr = (INPUT * n)(*inputs)
    ctypes.set_last_error(0)
    sent = user32.SendInput(n, arr, ctypes.sizeof(INPUT))
    if sent != n:
        err = ctypes.get_last_error()
        raise ctypes.WinError(err if err else 0)


def _mouse_input(dx: int = 0, dy: int = 0, data: int = 0, flags: int = 0) -> INPUT:
    inp = INPUT()
    inp.type = INPUT_MOUSE
    inp.mi = MOUSEINPUT(dx=dx, dy=dy, mouseData=data & 0xFFFFFFFF, dwFlags=flags, time=0, dwExtraInfo=0)
    return inp


def _key_input(vk: int = 0, scan: int = 0, flags: int = 0) -> INPUT:
    inp = INPUT()
    inp.type = INPUT_KEYBOARD
    inp.ki = KEYBDINPUT(wVk=vk, wScan=scan, dwFlags=flags, time=0, dwExtraInfo=0)
    return inp


# --- mouse -----------------------------------------------------------------

def get_cursor_pos() -> tuple[int, int]:
    pt = wt.POINT()
    user32.GetCursorPos(ctypes.byref(pt))
    return (pt.x, pt.y)


def set_cursor_pos(x: int, y: int) -> bool:
    return bool(user32.SetCursorPos(int(x), int(y)))


def virtual_screen() -> tuple[int, int, int, int]:
    return (
        user32.GetSystemMetrics(SM_XVIRTUALSCREEN),
        user32.GetSystemMetrics(SM_YVIRTUALSCREEN),
        user32.GetSystemMetrics(SM_CXVIRTUALSCREEN),
        user32.GetSystemMetrics(SM_CYVIRTUALSCREEN),
    )


def _normalize_abs(x: int, y: int) -> tuple[int, int]:
    """Convert physical pixels to the 0..65535 virtual-desktop space."""
    left, top, w, h = virtual_screen()
    nx = int(round((x - left) * 65535.0 / max(1, w - 1)))
    ny = int(round((y - top) * 65535.0 / max(1, h - 1)))
    nx = max(0, min(65535, nx))
    ny = max(0, min(65535, ny))
    return nx, ny


def mouse_move_absolute(x: int, y: int) -> None:
    nx, ny = _normalize_abs(x, y)
    _send([_mouse_input(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)])


def mouse_move_relative(dx: int, dy: int) -> None:
    _send([_mouse_input(int(dx), int(dy), 0, MOUSEEVENTF_MOVE)])


def mouse_move_relative_steps(dx: int, dy: int, steps: int, interval_s: float = 0.005) -> None:
    """Relative move split into `steps` small moves (a drag-like path)."""
    for i in range(steps):
        # send integer steps, remainder on the last step
        sx = dx // steps + (dx % steps if i == steps - 1 else 0)
        sy = dy // steps + (dy % steps if i == steps - 1 else 0)
        mouse_move_relative(sx, sy)
        if interval_s > 0:
            time.sleep(interval_s)


def mouse_button(button: str, down: bool) -> None:
    down_flag, up_flag = _BUTTON_FLAGS[button]
    _send([_mouse_input(0, 0, 0, down_flag if down else up_flag)])


def mouse_click(button: str = "left", hold_ms: float = 20.0) -> None:
    down_flag, up_flag = _BUTTON_FLAGS[button]
    _send([_mouse_input(0, 0, 0, down_flag), _mouse_input(0, 0, 0, up_flag)])
    if hold_ms > 0:
        # when a real hold is wanted the caller should use mouse_button();
        # keep click atomic (down+up in one SendInput batch) like a physical tap
        pass


def mouse_wheel(delta: int) -> None:
    _send([_mouse_input(0, 0, int(delta), MOUSEEVENTF_WHEEL)])


def mouse_hwheel(delta: int) -> None:
    _send([_mouse_input(0, 0, int(delta), MOUSEEVENTF_HWHEEL)])


# --- keyboard --------------------------------------------------------------

def _resolve_vk(vk: int | str) -> int:
    if isinstance(vk, int):
        return vk
    key = vk.lower()
    if key not in VK:
        raise KeyError(f"unknown VK name: {vk}")
    return VK[key]


def key_vk(vk: int | str, up: bool = False, scan: int | None = None) -> None:
    code = _resolve_vk(vk)
    flags = 0
    if code in _EXTENDED_VKS:
        flags |= KEYEVENTF_EXTENDEDKEY
    if scan is not None:
        flags |= KEYEVENTF_SCANCODE
    if up:
        flags |= KEYEVENTF_KEYUP
    _send([_key_input(vk=code if scan is None else 0, scan=scan or 0, flags=flags)])


def key_press_vk(vk: int | str, hold_ms: float = 0.0) -> None:
    key_vk(vk, up=False)
    if hold_ms > 0:
        time.sleep(hold_ms / 1000.0)
    key_vk(vk, up=True)


def key_combo(mods: list[str], vk: int | str, hold_ms: float = 0.0) -> None:
    for m in mods:
        key_vk(m, up=False)
    key_press_vk(vk, hold_ms=hold_ms)
    for m in reversed(mods):
        key_vk(m, up=True)


def key_scancode(vk: int | str, up: bool = False) -> None:
    code = _resolve_vk(vk)
    scan = user32.MapVirtualKeyW(code, 0) & 0xFF
    flags = KEYEVENTF_SCANCODE
    if code in _EXTENDED_VKS:
        flags |= KEYEVENTF_EXTENDEDKEY
    if up:
        flags |= KEYEVENTF_KEYUP
    _send([_key_input(vk=0, scan=scan, flags=flags)])


def _utf16_units(text: str) -> list[int]:
    raw = text.encode("utf-16-le")
    return [raw[i] | (raw[i + 1] << 8) for i in range(0, len(raw), 2)]


def send_text(text: str, batch: bool = True) -> None:
    """Type arbitrary Unicode text via KEYEVENTF_UNICODE.

    Each UTF-16 code unit is sent as scan-code payload (wVk=0).  Characters
    outside the BMP (emoji) become two code units (a surrogate pair) sent
    back-to-back as separate events.
    """
    inputs: list[INPUT] = []
    for unit in _utf16_units(text):
        inputs.append(_key_input(vk=0, scan=unit, flags=KEYEVENTF_UNICODE))
        inputs.append(_key_input(vk=0, scan=unit, flags=KEYEVENTF_UNICODE | KEYEVENTF_KEYUP))
        if not batch:
            _send([inputs[-2], inputs[-1]])
            time.sleep(0.002)
    if batch:
        _send(inputs)


def send_text_delayed(text: str, delay_ms: float = 5.0) -> None:
    for ch in text:
        send_text(ch)
        time.sleep(delay_ms / 1000.0)


if __name__ == "__main__":
    # minimal self-test (no window needed): absolute move round trip
    from common import enable_dpi_awareness

    print(enable_dpi_awareness())
    orig = get_cursor_pos()
    print("virtual screen", virtual_screen(), "cursor", orig)
    target = (orig[0] + 40 if orig[0] + 40 < virtual_screen()[2] else orig[0] - 40, orig[1])
    mouse_move_absolute(*target)
    time.sleep(0.05)
    got = get_cursor_pos()
    print("moved to", target, "->", got, "err", (got[0] - target[0], got[1] - target[1]))
    set_cursor_pos(*orig)
    print("restored", get_cursor_pos())
