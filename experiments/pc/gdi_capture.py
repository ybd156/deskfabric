"""GDI BitBlt screen capture in pure ctypes (no Pillow).

This is the pattern a Rust `windows`-crate implementation would use:
GetDC(NULL) -> CreateCompatibleDC -> CreateDIBSection(32bpp top-down) ->
BitBlt(SRCCOPY | CAPTUREBLT) -> read BGRA bytes.

Pillow's ImageGrab goes through the same GDI path (grab via
Image.core.grabscreen_win32), so this module is both:
  * a reference for the Rust agent, and
  * a lower-bound benchmark (raw capture without Pillow object overhead).
"""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import time

user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)

SRCCOPY = 0x00CC0020
CAPTUREBLT = 0x40000000
DIB_RGB_COLORS = 0
BI_RGB = 0


class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", wt.DWORD),
        ("biWidth", wt.LONG),
        ("biHeight", wt.LONG),
        ("biPlanes", wt.WORD),
        ("biBitCount", wt.WORD),
        ("biCompression", wt.DWORD),
        ("biSizeImage", wt.DWORD),
        ("biXPelsPerMeter", wt.LONG),
        ("biYPelsPerMeter", wt.LONG),
        ("biClrUsed", wt.DWORD),
        ("biClrImportant", wt.DWORD),
    ]


class BITMAPINFO(ctypes.Structure):
    _fields_ = [("bmiHeader", BITMAPINFOHEADER), ("bmiColors", wt.DWORD * 3)]


gdi32.CreateCompatibleDC.argtypes = [wt.HDC]
gdi32.CreateCompatibleDC.restype = wt.HDC
gdi32.CreateDIBSection.argtypes = [
    wt.HDC, ctypes.POINTER(BITMAPINFO), wt.UINT,
    ctypes.POINTER(ctypes.c_void_p), wt.HANDLE, wt.DWORD]
gdi32.CreateDIBSection.restype = wt.HBITMAP
gdi32.SelectObject.argtypes = [wt.HDC, wt.HGDIOBJ]
gdi32.SelectObject.restype = wt.HGDIOBJ
gdi32.BitBlt.argtypes = [
    wt.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
    wt.HDC, ctypes.c_int, ctypes.c_int, wt.DWORD]
gdi32.BitBlt.restype = wt.BOOL
gdi32.DeleteObject.argtypes = [wt.HGDIOBJ]
gdi32.DeleteDC.argtypes = [wt.HDC]
gdi32.SetStretchBltMode.argtypes = [wt.HDC, ctypes.c_int]
gdi32.SetStretchBltMode.restype = ctypes.c_int
gdi32.SetBrushOrgEx.argtypes = [wt.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
gdi32.SetBrushOrgEx.restype = wt.BOOL
gdi32.StretchBlt.argtypes = [
    wt.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
    wt.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wt.DWORD]
gdi32.StretchBlt.restype = wt.BOOL
user32.GetDC.argtypes = [wt.HWND]
user32.GetDC.restype = wt.HDC
user32.ReleaseDC.argtypes = [wt.HWND, wt.HDC]
user32.ReleaseDC.restype = ctypes.c_int

# StretchBlt modes (wingdi.h)
BLACKONWHITE = 1
COLORONCOLOR = 3
HALFTONE = 4


class GdiScreenCapture:
    """Capture the virtual screen (all monitors) into a reusable DIB section."""

    def __init__(self, left: int, top: int, width: int, height: int,
                 flags: int = SRCCOPY | CAPTUREBLT):
        self.left = left
        self.top = top
        self.width = width
        self.height = height
        self.stride = width * 4
        self.flags = flags
        self._src_dc = user32.GetDC(None)
        if not self._src_dc:
            raise ctypes.WinError(ctypes.get_last_error())
        self._mem_dc = gdi32.CreateCompatibleDC(self._src_dc)
        if not self._mem_dc:
            raise ctypes.WinError(ctypes.get_last_error())
        bmi = BITMAPINFO()
        bmi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
        bmi.bmiHeader.biWidth = width
        bmi.bmiHeader.biHeight = -height  # negative => top-down
        bmi.bmiHeader.biPlanes = 1
        bmi.bmiHeader.biBitCount = 32
        bmi.bmiHeader.biCompression = BI_RGB
        self._bits = ctypes.c_void_p()
        self._bmp = gdi32.CreateDIBSection(
            self._mem_dc, ctypes.byref(bmi), DIB_RGB_COLORS,
            ctypes.byref(self._bits), None, 0)
        if not self._bmp or not self._bits:
            raise ctypes.WinError(ctypes.get_last_error())
        self._old = gdi32.SelectObject(self._mem_dc, self._bmp)

    def capture(self) -> bytes:
        """One BitBlt; returns raw BGRA bytes (w*h*4)."""
        ok = gdi32.BitBlt(
            self._mem_dc, 0, 0, self.width, self.height,
            self._src_dc, self.left, self.top, self.flags)
        if not ok:
            raise ctypes.WinError(ctypes.get_last_error())
        return ctypes.string_at(self._bits, self.width * self.height * 4)

    def capture_region(self, x: int, y: int, w: int, h: int) -> bytes:
        """BitBlt only a sub-rectangle (screen coords) into the top-left of
        the DIB; returns w*h*4 BGRA bytes.  Used to size dirty-rect updates."""
        if x < self.left or y < self.top or x + w > self.left + self.width or y + h > self.top + self.height:
            raise ValueError("region outside captured screen")
        ok = gdi32.BitBlt(
            self._mem_dc, 0, 0, w, h,
            self._src_dc, x, y, self.flags)
        if not ok:
            raise ctypes.WinError(ctypes.get_last_error())
        row = w * 4
        base = ctypes.cast(self._bits, ctypes.POINTER(ctypes.c_ubyte))
        stride = self.stride
        if w == self.width:
            return ctypes.string_at(self._bits, row * h)
        out = bytearray()
        for yy in range(h):
            out += ctypes.string_at(ctypes.addressof(base.contents) + yy * stride, row)
        return bytes(out)

    def capture_into(self, buf: ctypes.Array) -> None:
        """BitBlt straight into a caller-provided buffer of size w*h*4."""
        ok = gdi32.BitBlt(
            self._mem_dc, 0, 0, self.width, self.height,
            self._src_dc, self.left, self.top, self.flags)
        if not ok:
            raise ctypes.WinError(ctypes.get_last_error())
        ctypes.memmove(buf, self._bits, self.width * self.height * 4)

    def close(self) -> None:
        try:
            if getattr(self, "_old", None):
                gdi32.SelectObject(self._mem_dc, self._old)
            if getattr(self, "_bmp", None):
                gdi32.DeleteObject(self._bmp)
            if getattr(self, "_mem_dc", None):
                gdi32.DeleteDC(self._mem_dc)
            if getattr(self, "_src_dc", None):
                user32.ReleaseDC(None, self._src_dc)
        finally:
            self._old = self._bmp = self._mem_dc = self._src_dc = None

    def __enter__(self) -> "GdiScreenCapture":
        return self

    def __exit__(self, *exc) -> None:  # noqa: ANN002
        self.close()


class GdiStretchCapture:
    """Experimental: combine capture + downscale in one GDI call.

    StretchBlt(screen DC -> DIB of size dst_w x dst_h) with HALFTONE mode
    (or COLORONCOLOR).  Measured in bench_presets.py: see docs/spikes/pc.md.
    Requires per-monitor DPI awareness to be set before calling.
    """

    def __init__(self, left: int, top: int, src_w: int, src_h: int,
                 dst_w: int, dst_h: int, mode: int = HALFTONE,
                 flags: int = SRCCOPY | CAPTUREBLT):
        self.left = left
        self.top = top
        self.src_w = src_w
        self.src_h = src_h
        self.dst_w = dst_w
        self.dst_h = dst_h
        self.mode = mode
        self.flags = flags
        self.stride = dst_w * 4
        self._src_dc = user32.GetDC(None)
        if not self._src_dc:
            raise ctypes.WinError(ctypes.get_last_error())
        self._mem_dc = gdi32.CreateCompatibleDC(self._src_dc)
        if not self._mem_dc:
            raise ctypes.WinError(ctypes.get_last_error())
        bmi = BITMAPINFO()
        bmi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
        bmi.bmiHeader.biWidth = dst_w
        bmi.bmiHeader.biHeight = -dst_h  # negative => top-down
        bmi.bmiHeader.biPlanes = 1
        bmi.bmiHeader.biBitCount = 32
        bmi.bmiHeader.biCompression = BI_RGB
        self._bits = ctypes.c_void_p()
        self._bmp = gdi32.CreateDIBSection(
            self._mem_dc, ctypes.byref(bmi), DIB_RGB_COLORS,
            ctypes.byref(self._bits), None, 0)
        if not self._bmp or not self._bits:
            raise ctypes.WinError(ctypes.get_last_error())
        self._old = gdi32.SelectObject(self._mem_dc, self._bmp)

    def capture(self) -> bytes:
        """One StretchBlt; returns raw BGRA bytes (dst_w*dst_h*4)."""
        gdi32.SetStretchBltMode(self._mem_dc, self.mode)
        if self.mode == HALFTONE:
            # MSDN: SetBrushOrgEx must follow SetStretchBltMode(HALFTONE).
            gdi32.SetBrushOrgEx(self._mem_dc, 0, 0, None)
        ok = gdi32.StretchBlt(
            self._mem_dc, 0, 0, self.dst_w, self.dst_h,
            self._src_dc, self.left, self.top, self.src_w, self.src_h, self.flags)
        if not ok:
            raise ctypes.WinError(ctypes.get_last_error())
        return ctypes.string_at(self._bits, self.stride * self.dst_h)

    def close(self) -> None:
        try:
            if getattr(self, "_old", None):
                gdi32.SelectObject(self._mem_dc, self._old)
            if getattr(self, "_bmp", None):
                gdi32.DeleteObject(self._bmp)
            if getattr(self, "_mem_dc", None):
                gdi32.DeleteDC(self._mem_dc)
            if getattr(self, "_src_dc", None):
                user32.ReleaseDC(None, self._src_dc)
        finally:
            self._old = self._bmp = self._mem_dc = self._src_dc = None

    def __enter__(self) -> "GdiStretchCapture":
        return self

    def __exit__(self, *exc) -> None:  # noqa: ANN002
        self.close()


if __name__ == "__main__":  # tiny smoke test
    from common import enable_dpi_awareness, virtual_screen_rect

    print(enable_dpi_awareness())
    vr = virtual_screen_rect()
    with GdiScreenCapture(vr["left"], vr["top"], vr["width"], vr["height"]) as cap:
        t0 = time.perf_counter()
        raw = cap.capture()
        t1 = time.perf_counter()
    print(f"captured {len(raw)} bytes in {(t1 - t0) * 1000:.1f} ms")
