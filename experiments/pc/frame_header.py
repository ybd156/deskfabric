"""PROTOCOL v1.1 §7 screen-frame header codec + validator + self-test vectors.

Wire format (all big-endian), 24-byte fixed header followed by one JPEG:

    off  size  field            type   constraint
    0    2     magic            bytes  b"RD"
    2    1     version          u8     0x01
    3    1     flags            u8     bit0 KEYFRAME (MJPEG: always 1), bits1-7 == 0
    4    4     seq              u32    1.. (0 = host not streaming yet)
    8    8     capture_ts_ms    u64    Unix ms
    16   2     width            u16    1..7680
    18   2     height           u16    1..7680
    20   4     jpeg_bytes       u32    4..524264   <-- v1.1 errata: u32 BE, no reserved u16

    total length in [28, 524288]; length == 24 + jpeg_bytes;
    payload starts FF D8 and ends FF D9.

This module is the Python reference used by the t4 spike to (a) validate that
measured JPEG frames fit the frozen wire limits and (b) pin the v1.1 errata
golden/boundary/negative vectors (§7 / §13).  The production implementation
lives in the Rust shared protocol crate (crates/rd-protocol) and the clients.
"""
from __future__ import annotations

import json
import struct
import sys

HEADER_LEN = 24
MAX_FRAME_BYTES = 524288          # PROTOCOL §7 rule 6 / §10 FRAME_TOO_LARGE
MAX_JPEG_BYTES = MAX_FRAME_BYTES - HEADER_LEN   # 524264
MIN_JPEG_BYTES = 4                # smallest FF D8 .. FF D9
MIN_FRAME_BYTES = HEADER_LEN + MIN_JPEG_BYTES   # 28
MAX_DIM = 7680

# magic, version, flags, seq, ts_ms, width, height, jpeg_bytes  = 2+1+1+4+8+2+2+4 = 24
_HEADER = struct.Struct(">2sBBIQHHI")

# PROTOCOL §7 golden vector after the v1.1 errata (jpeg_bytes u32 BE).
GOLDEN_FRAME_HEX = (
    "5244010100000001000001A2A126BC0003C0021C0000000C"
    "FFD8FFE000104A464946FFD9"
)
GOLDEN_FIELDS = {
    "magic": b"RD", "version": 1, "flags": 1, "seq": 1,
    "capture_ts_ms": 1798000000000, "width": 960, "height": 540,
    "jpeg_bytes": 12,
}


class FrameError(ValueError):
    """Raised with the PROTOCOL §10 error code that fits the violation."""

    def __init__(self, code: str, message: str):
        super().__init__(f"{code}: {message}")
        self.code = code


def encode_header(seq: int, ts_ms: int, width: int, height: int,
                  jpeg_bytes: int, flags: int = 1) -> bytes:
    """Pack the 24-byte header (host encoder side)."""
    if not isinstance(seq, int) or not (0 <= seq <= 0xFFFFFFFF):
        raise FrameError("INVALID_ACTION", "seq out of u32 range")
    if not isinstance(ts_ms, int) or not (0 <= ts_ms <= 0xFFFFFFFFFFFFFFFF):
        raise FrameError("INVALID_ACTION", "capture_ts_ms out of u64 range")
    if not (1 <= width <= MAX_DIM) or not (1 <= height <= MAX_DIM):
        raise FrameError("INVALID_FRAME", f"bad dimensions {width}x{height}")
    if flags & ~0x01:
        raise FrameError("INVALID_FRAME", f"reserved flag bits set: 0x{flags:02x}")
    if jpeg_bytes > MAX_JPEG_BYTES:
        raise FrameError("FRAME_TOO_LARGE", f"jpeg_bytes={jpeg_bytes} > {MAX_JPEG_BYTES}")
    if jpeg_bytes < MIN_JPEG_BYTES:
        raise FrameError("INVALID_FRAME", f"jpeg_bytes={jpeg_bytes} < {MIN_JPEG_BYTES}")
    return _HEADER.pack(b"RD", 1, flags, seq, ts_ms, width, height, jpeg_bytes)


def decode_header(header: bytes) -> dict:
    if len(header) < HEADER_LEN:
        raise FrameError("INVALID_FRAME", "short header")
    magic, version, flags, seq, ts_ms, width, height, jpeg_bytes = _HEADER.unpack_from(header, 0)
    return {"magic": magic, "version": version, "flags": flags, "seq": seq,
            "capture_ts_ms": ts_ms, "width": width, "height": height,
            "jpeg_bytes": jpeg_bytes}


def build_frame(seq: int, ts_ms: int, width: int, height: int,
                jpeg: bytes, flags: int = 1) -> bytes:
    """Return header + jpeg.  Encoders MUST build frames through this (or the
    Rust equivalent) so jpeg_bytes can never drift from the payload length.

    If the encoded JPEG would exceed 524264 bytes the caller must lower quality
    or resolution first; this function raises FrameError("FRAME_TOO_LARGE").
    """
    frame = encode_header(seq, ts_ms, width, height, len(jpeg), flags) + bytes(jpeg)
    ok, code, why = validate_frame(frame)
    if not ok:
        raise FrameError(code or "INVALID_FRAME", why or "invalid frame")
    return frame


def validate_frame(frame: bytes) -> tuple[bool, str | None, str | None]:
    """Mirror of the relay/controller frame checks (PROTOCOL §7 rules 1-3, 6).

    Returns (ok, error_code, detail); error_code uses PROTOCOL §10 names.
    Relay-side rules (seq jump accounting, INVALID_FRAME rate limiting, close
    after 10 invalid frames / 10 s) are not modelled here.
    """
    n = len(frame)
    if n < MIN_FRAME_BYTES:
        return False, "INVALID_FRAME", f"length {n} < {MIN_FRAME_BYTES}"
    h = decode_header(frame)
    if h["magic"] != b"RD":
        return False, "INVALID_FRAME", f"bad magic {h['magic'].hex()}"
    if h["version"] != 0x01:
        return False, "INVALID_FRAME", f"bad version {h['version']}"
    if h["flags"] & ~0x01:
        return False, "INVALID_FRAME", f"reserved flag bits 0x{h['flags']:02x}"
    if not (1 <= h["width"] <= MAX_DIM and 1 <= h["height"] <= MAX_DIM):
        return False, "INVALID_FRAME", f"dims {h['width']}x{h['height']}"
    jb = h["jpeg_bytes"]
    if jb < MIN_JPEG_BYTES:
        return False, "INVALID_FRAME", f"jpeg_bytes {jb} < {MIN_JPEG_BYTES}"
    if n > MAX_FRAME_BYTES or jb > MAX_JPEG_BYTES:
        return False, "FRAME_TOO_LARGE", f"frame {n} bytes / jpeg_bytes {jb} exceeds 512 KiB limit"
    if n != HEADER_LEN + jb:
        return False, "INVALID_FRAME", f"length {n} != 24 + jpeg_bytes {jb}"
    payload = frame[HEADER_LEN:]
    if payload[0] != 0xFF or payload[1] != 0xD8:
        return False, "INVALID_FRAME", "payload does not start with FF D8"
    if payload[-2] != 0xFF or payload[-1] != 0xD9:
        return False, "INVALID_FRAME", "payload does not end with FF D9"
    return True, None, None


def _pseudo_jpeg(n: int) -> bytes:
    """n bytes that satisfy the structural SOI/EOI checks (not decodable)."""
    return b"\xff\xd8" + b"\x00" * (n - 4) + b"\xff\xd9"


def self_test() -> dict:
    """Golden + boundary + negative vectors from PROTOCOL §7 / §13."""
    checks: list[dict] = []

    def chk(name: str, cond: bool, want: str, got: str) -> None:
        checks.append({"name": name, "ok": bool(cond), "want": want, "got": got})

    def bad(name: str, frame: bytes, want_code: str) -> None:
        ok, code, why = validate_frame(frame)
        chk(name, (not ok) and code == want_code, f"reject {want_code}", f"ok={ok} {code} {why}")

    # --- golden vector -----------------------------------------------------
    golden = bytes.fromhex(GOLDEN_FRAME_HEX)
    chk("golden_total_len_36", len(golden) == 36, "36", str(len(golden)))
    fields = decode_header(golden)
    chk("golden_fields", fields == GOLDEN_FIELDS, json.dumps(GOLDEN_FIELDS, default=str),
        json.dumps(fields, default=str))
    ok, code, why = validate_frame(golden)
    chk("golden_valid", ok, "ok", f"ok={ok} {code} {why}")
    rebuilt = build_frame(1, 1798000000000, 960, 540, golden[HEADER_LEN:])
    chk("golden_rebuild_identical", rebuilt == golden, "identical", rebuilt.hex().upper())

    # --- v1.1 errata boundary vectors (must be legal) -----------------------
    for jb, total, tail in ((65536, 65560, "00010000"), (102400, 102424, "00019000")):
        fr = build_frame(7, 1798000000123, 960, 540, _pseudo_jpeg(jb))
        ok, code, why = validate_frame(fr)
        chk(f"boundary_jpeg_bytes_{jb}_legal",
            ok and len(fr) == total and fr[20:24].hex() == tail,
            f"valid len={total} hdr20={tail}",
            f"ok={ok} {code or ''} {why or ''} len={len(fr)} hdr20={fr[20:24].hex()}".strip())

    fr_max = build_frame(8, 1798000000124, 1280, 720, _pseudo_jpeg(MAX_JPEG_BYTES))
    ok, code, why = validate_frame(fr_max)
    chk("boundary_jpeg_bytes_524264_legal", ok and len(fr_max) == MAX_FRAME_BYTES,
        "valid len=524288", f"ok={ok} {code or ''} {why or ''} len={len(fr_max)}".strip())

    # declared 524265 / payload 524265: 24 + jpeg = 524289 > 512 KiB -> FRAME_TOO_LARGE
    oversize = _HEADER.pack(b"RD", 1, 1, 9, 1, 1280, 720, MAX_JPEG_BYTES + 1) + _pseudo_jpeg(MAX_JPEG_BYTES + 1)
    bad("boundary_jpeg_bytes_524265_FRAME_TOO_LARGE", oversize, "FRAME_TOO_LARGE")

    # --- negative vectors from §13 (must be INVALID_FRAME) -------------------
    bad("neg_magic_5245", bytes.fromhex("5245") + golden[2:], "INVALID_FRAME")
    bad("neg_version_02", golden[:2] + b"\x02" + golden[3:], "INVALID_FRAME")
    bad("neg_flags_02", golden[:3] + bytes([0x02]) + golden[4:], "INVALID_FRAME")
    bad("neg_jpeg_bytes_0", _HEADER.pack(b"RD", 1, 1, 1, 1, 960, 540, 0) + _pseudo_jpeg(4), "INVALID_FRAME")
    bad("neg_len_mismatch_declared_13_payload_12",
        _HEADER.pack(b"RD", 1, 1, 1, 1, 960, 540, 13) + golden[HEADER_LEN:], "INVALID_FRAME")
    bad("neg_len_mismatch_declared_65536_total_36",
        _HEADER.pack(b"RD", 1, 1, 1, 1, 960, 540, 65536) + golden[HEADER_LEN:], "INVALID_FRAME")
    bad("neg_missing_FFD9", golden[:-2] + b"\x00\x00", "INVALID_FRAME")
    bad("neg_total_len_24_no_payload", golden[:HEADER_LEN], "INVALID_FRAME")
    bad("neg_width_0", _HEADER.pack(b"RD", 1, 1, 1, 1, 0, 540, 12) + _pseudo_jpeg(12), "INVALID_FRAME")
    bad("neg_bad_soi", golden[:HEADER_LEN] + b"\x00\x00" + golden[HEADER_LEN + 2:], "INVALID_FRAME")

    passed = sum(1 for c in checks if c["ok"])
    return {"passed": passed, "failed": len(checks) - passed, "checks": checks}


if __name__ == "__main__":
    res = self_test()
    print(json.dumps(res, ensure_ascii=False, indent=2))
    sys.exit(0 if res["failed"] == 0 else 1)
