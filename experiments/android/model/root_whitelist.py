"""Executable reference model of the frozen Android root whitelist (spike t3).

Source of truth: docs/ARCHITECTURE.md §5.2 (RootBackend, frozen) and
docs/PROTOCOL.md §6 (input action whitelist) / §6.2 (key codes).
This module is a pure-Python specification used to unit-test the rules that
agents/android/core/ (task t9) and agents/android/phone/ (task t10) must
implement in Kotlin. It performs no I/O.

Frozen rules encoded here
-------------------------
* Detection: exactly ``su -c id`` (5 s timeout); stdout matching ``uid=0``
  means root is available.
* Whitelisted binaries (through su): ``id``, ``screencap -p`` (only ``-p``, no
  ``-d`` / file argument), ``input tap|swipe|roll|keyevent|text``, ``wm size``.
* Every token that ends up inside the ``su -c`` string must match
  ``^[A-Za-z0-9_.%-]+$``; integers are range-checked explicitly; any
  whitespace, quote or shell metacharacter is rejected.
* ``input keyevent`` accepts only a KEYCODE_* name derived from PROTOCOL §6.2
  (never a raw number, never an arbitrary string).
* ``input text`` accepts ASCII 0x20..0x7E only, encodes space as ``%s``, and
  returns UNSUPPORTED_ACTION for non-ASCII text, for characters that cannot be
  represented by the safe token class (shell metacharacters), for newlines/tabs
  and for non-press key actions / modifiers (root backend cannot chord keys).
* Each command has a 3 s timeout (``COMMAND_TIMEOUT_MS``); 3 consecutive
  failures trigger the BackendManager fallback (see backend_fsm.py).
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from enum import Enum
from typing import Any, Mapping

# ---------------------------------------------------------------------------
# Constants that are part of the frozen contract
# ---------------------------------------------------------------------------

PROBE_TIMEOUT_MS = 5_000       # `su -c id` detection timeout (ARCH §5.2)
COMMAND_TIMEOUT_MS = 3_000     # every whitelisted command (ARCH §5.2)
ROOT_FAILURE_THRESHOLD = 3     # consecutive failures → fallback (ARCH §5.2)

SAFE_TOKEN_RE = re.compile(r"^[A-Za-z0-9_.%-]+$")
_INT_RE = re.compile(r"^(0|[1-9][0-9]*)$")

# Key codes: PROTOCOL §6.2 protocol code -> (Android KEYCODE_* name, numeric keycode)
KEYCODE_MAP: dict[str, tuple[str, int]] = {
    "Enter": ("KEYCODE_ENTER", 66),
    "Escape": ("KEYCODE_ESCAPE", 111),
    "Tab": ("KEYCODE_TAB", 61),
    "Backspace": ("KEYCODE_DEL", 67),
    "Delete": ("KEYCODE_FORWARD_DEL", 112),
    "Insert": ("KEYCODE_INSERT", 124),
    "Home": ("KEYCODE_HOME", 3),
    "End": ("KEYCODE_MOVE_END", 123),
    "PageUp": ("KEYCODE_PAGE_UP", 92),
    "PageDown": ("KEYCODE_PAGE_DOWN", 93),
    "ArrowUp": ("KEYCODE_DPAD_UP", 19),
    "ArrowDown": ("KEYCODE_DPAD_DOWN", 20),
    "ArrowLeft": ("KEYCODE_DPAD_LEFT", 21),
    "ArrowRight": ("KEYCODE_DPAD_RIGHT", 22),
    "DpadUp": ("KEYCODE_DPAD_UP", 19),
    "DpadDown": ("KEYCODE_DPAD_DOWN", 20),
    "DpadLeft": ("KEYCODE_DPAD_LEFT", 21),
    "DpadRight": ("KEYCODE_DPAD_RIGHT", 22),
    "DpadCenter": ("KEYCODE_DPAD_CENTER", 23),
    "Back": ("KEYCODE_BACK", 4),
    "Menu": ("KEYCODE_MENU", 82),
    "Space": ("KEYCODE_SPACE", 62),
    "F1": ("KEYCODE_F1", 131),
    "F2": ("KEYCODE_F2", 132),
    "F3": ("KEYCODE_F3", 133),
    "F4": ("KEYCODE_F4", 134),
    "F5": ("KEYCODE_F5", 135),
    "F6": ("KEYCODE_F6", 136),
    "F7": ("KEYCODE_F7", 137),
    "F8": ("KEYCODE_F8", 138),
    "F9": ("KEYCODE_F9", 139),
    "F10": ("KEYCODE_F10", 140),
    "F11": ("KEYCODE_F11", 141),
    "F12": ("KEYCODE_F12", 142),
}

SUPPORTED_PROTOCOL_KEYS = frozenset(KEYCODE_MAP)

# Modifiers are protocol-valid but cannot be expressed by `input keyevent`
# (no separate down/up); the root backend answers UNSUPPORTED_ACTION.
MODIFIER_CODES = frozenset({
    "ShiftLeft", "ShiftRight", "ControlLeft", "ControlRight",
    "AltLeft", "AltRight", "MetaLeft", "MetaRight",
})

SWIPE_MS_MIN, SWIPE_MS_MAX = 50, 3000
SWIPE_MS_DEFAULT = 300         # PROTOCOL §6.1 duration_ms?=300
ROLL_MIN, ROLL_MAX = -20, 20
TEXT_MAX_CHARS = 1024          # PROTOCOL §6.1
TEXT_MAX_BYTES = 4096


class SuFlavor(Enum):
    """Launch shapes for the su binary.

    SU_C is the frozen, required detection form (``su -c id``). The other two
    are device-compatibility variants documented in docs/spikes/android.md
    (KernelSU / SuperSU argv styles) and must only be used after ``su -c``
    itself was shown to be unusable on that device.
    """

    SU_C = "su -c"
    SU_0_SH_C = "su 0 sh -c"
    SU_0_ARGV = "su 0 argv"


# Host-facing protocol error codes (PROTOCOL §5.6 / §10.2)
INVALID_ACTION = "INVALID_ACTION"
UNSUPPORTED_ACTION = "UNSUPPORTED_ACTION"
ACTION_FAILED = "ACTION_FAILED"


class WhitelistError(ValueError):
    """Rejection raised by the whitelist. ``protocol`` is the wire error code."""

    def __init__(self, code: str, message: str, protocol: str = INVALID_ACTION):
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message
        self.protocol = protocol


@dataclass(frozen=True)
class CommandPlan:
    """Validated, shell-safe root command.

    ``argv`` is the argument vector of the whitelisted binary itself (without
    su). ``su_argv`` is what ProcessBuilder actually launches with the default
    frozen flavor ``su -c``. ``su_string`` is the single ``-c`` argument.
    """

    action: str
    argv: tuple[str, ...]
    su_argv: tuple[str, ...]
    su_string: str


# ---------------------------------------------------------------------------
# Validation helpers
# ---------------------------------------------------------------------------

def _int_arg(value: Any, name: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise WhitelistError("E_ARG_TYPE", f"{name} must be an integer")
    return value


def _bounded(value: Any, name: str, lo: int, hi: int) -> int:
    iv = _int_arg(value, name)
    if iv < lo or iv > hi:
        raise WhitelistError("E_ARG_RANGE", f"{name}={iv} outside [{lo},{hi}]")
    return iv


def _coord(value: Any, name: str, limit: int) -> int:
    return _bounded(value, name, 0, limit - 1)


def _screen(screen_w: Any, screen_h: Any) -> tuple[int, int]:
    w = _bounded(screen_w, "screen_w", 1, 7680)
    h = _bounded(screen_h, "screen_h", 1, 7680)
    return w, h


# ---------------------------------------------------------------------------
# Whitelisted commands (frozen table ARCH §5.2)
# ---------------------------------------------------------------------------

def plan_id() -> CommandPlan:
    """Root detection: ``su -c id`` with a 5 s timeout."""
    return _seal("id", ("id",), SuFlavor.SU_C)


def plan_wm_size() -> CommandPlan:
    return _seal("wm_size", ("wm", "size"), SuFlavor.SU_C)


def plan_screencap() -> CommandPlan:
    """``screencap -p`` only: PNG on stdout. No -d, no file path."""
    return _seal("screencap", ("screencap", "-p"), SuFlavor.SU_C)


def plan_tap(x: Any, y: Any, *, screen_w: int, screen_h: int) -> CommandPlan:
    w, h = _screen(screen_w, screen_h)
    px = _coord(x, "x", w)
    py = _coord(y, "y", h)
    return _seal("tap", ("input", "tap", str(px), str(py)), SuFlavor.SU_C)


def plan_swipe(x1: Any, y1: Any, x2: Any, y2: Any, duration_ms: Any = SWIPE_MS_DEFAULT,
               *, screen_w: int, screen_h: int) -> CommandPlan:
    w, h = _screen(screen_w, screen_h)
    a = _coord(x1, "x1", w)
    b = _coord(y1, "y1", h)
    c = _coord(x2, "x2", w)
    d = _coord(y2, "y2", h)
    ms = _bounded(duration_ms, "duration_ms", SWIPE_MS_MIN, SWIPE_MS_MAX)
    return _seal("swipe", ("input", "swipe", str(a), str(b), str(c), str(d), str(ms)),
                 SuFlavor.SU_C)


def plan_roll(dx: Any, dy: Any) -> CommandPlan:
    """``input roll dx dy``; protocol scroll deltas are already integers in [-20,20]."""
    ix = _bounded(dx, "dx", ROLL_MIN, ROLL_MAX)
    iy = _bounded(dy, "dy", ROLL_MIN, ROLL_MAX)
    if ix == 0 and iy == 0:
        raise WhitelistError("E_ARG_RANGE", "dx and dy must not both be 0")
    return _seal("roll", ("input", "roll", str(ix), str(iy)), SuFlavor.SU_C)


def plan_keyevent(code: Any, *, key_action: Any = "press", modifiers: Any = ()) -> CommandPlan:
    """``input keyevent <KEYCODE_*>`` from PROTOCOL §6.2 only (no raw numbers)."""
    if not isinstance(code, str) or code not in KEYCODE_MAP:
        raise WhitelistError("E_KEY_UNSUPPORTED", f"key code {code!r} is not mapped",
                             protocol=UNSUPPORTED_ACTION)
    if key_action not in ("press", "down", "up"):
        raise WhitelistError("E_ARG_TYPE", "key action must be press|down|up")
    if key_action != "press":
        raise WhitelistError("E_KEY_ACTION_UNSUPPORTED",
                             "root input can only inject press", protocol=UNSUPPORTED_ACTION)
    if modifiers:
        if not isinstance(modifiers, (list, tuple)) or len(modifiers) > 4:
            raise WhitelistError("E_ARG_TYPE", "modifiers must be a list of <= 4 codes")
        for m in modifiers:
            if m not in MODIFIER_CODES:
                raise WhitelistError("E_ARG_TYPE", f"unknown modifier {m!r}")
        raise WhitelistError("E_MODIFIERS_UNSUPPORTED",
                             "root input keyevent cannot chord modifiers",
                             protocol=UNSUPPORTED_ACTION)
    name, _num = KEYCODE_MAP[code]
    return _seal("keyevent", ("input", "keyevent", name), SuFlavor.SU_C)


def encode_root_text(text: Any) -> str:
    """Validate protocol ``text`` for the root backend and return the argv token.

    Protocol accepts 1..1024 chars, printable + newline/tab. The root backend is
    stricter: only ASCII 0x20..0x7E, no newline/tab, and after replacing space
    with ``%s`` the token must satisfy SAFE_TOKEN_RE (so that it can sit inside
    the ``su -c`` string without quoting). Everything else -> UNSUPPORTED_ACTION.
    """
    if not isinstance(text, str):
        raise WhitelistError("E_ARG_TYPE", "text must be a string")
    if len(text) < 1 or len(text) > TEXT_MAX_CHARS:
        raise WhitelistError("E_ARG_RANGE", "text length outside [1,1024]")
    if len(text.encode("utf-8")) > TEXT_MAX_BYTES:
        raise WhitelistError("E_ARG_RANGE", "text exceeds 4096 UTF-8 bytes")
    for ch in text:
        o = ord(ch)
        if o < 0x20 or o > 0x7E:
            raise WhitelistError("E_TEXT_NON_ASCII",
                                 "root input text supports ASCII 0x20..0x7E only",
                                 protocol=UNSUPPORTED_ACTION)
    token = text.replace(" ", "%s")
    if not SAFE_TOKEN_RE.match(token):
        raise WhitelistError("E_TOKEN_UNSAFE",
                             "text contains characters outside [A-Za-z0-9_.%-]",
                             protocol=UNSUPPORTED_ACTION)
    # `input text` expands the two-character sequence %s to a space; a literal
    # "%s" typed by the user would silently become a space. Reject as ambiguous.
    if "%s" in text:
        raise WhitelistError("E_TEXT_AMBIGUOUS",
                             "literal %s cannot be represented by input text",
                             protocol=UNSUPPORTED_ACTION)
    return token


def plan_text(text: Any) -> CommandPlan:
    token = encode_root_text(text)
    return _seal("text", ("input", "text", token), SuFlavor.SU_C)


# ---------------------------------------------------------------------------
# Protocol-level planner: request maps 1:1 onto PROTOCOL §6.1 actions
# ---------------------------------------------------------------------------

def build_root_command(request: Mapping[str, Any], *, screen_w: Any, screen_h: Any,
                       flavor: SuFlavor = SuFlavor.SU_C) -> CommandPlan:
    """Translate one validated protocol action into a whitelisted root command.

    ``request`` uses the protocol's own field names so tests read like the wire
    format. Unmapped / unsupported actions raise WhitelistError with a wire code.
    """
    if not isinstance(request, Mapping):
        raise WhitelistError("E_ARG_TYPE", "request must be an object")
    action = request.get("action")
    allowed_fields = {
        "tap": {"action", "x", "y"},
        "swipe": {"action", "x1", "y1", "x2", "y2", "duration_ms"},
        "roll": {"action", "dx", "dy"},
        "keyevent": {"action", "code", "key_action", "modifiers"},
        "text": {"action", "text"},
        "screencap": {"action"},
        "wm_size": {"action"},
        "id": {"action"},
    }.get(action)
    if allowed_fields is not None and set(request) - allowed_fields:
        raise WhitelistError(
            "E_ACTION_DISALLOWED",
            f"unexpected field(s) for {action!r}: {sorted(set(request) - allowed_fields)}")
    if action == "tap":
        return _reflavor(plan_tap(request.get("x"), request.get("y"),
                                  screen_w=screen_w, screen_h=screen_h), flavor)
    if action == "swipe":
        return _reflavor(plan_swipe(
            request.get("x1"), request.get("y1"), request.get("x2"), request.get("y2"),
            request.get("duration_ms", SWIPE_MS_DEFAULT),
            screen_w=screen_w, screen_h=screen_h), flavor)
    if action == "roll":
        return _reflavor(plan_roll(request.get("dx"), request.get("dy")), flavor)
    if action == "keyevent":
        return _reflavor(plan_keyevent(
            request.get("code"),
            key_action=request.get("key_action", "press"),
            modifiers=request.get("modifiers", ())), flavor)
    if action == "text":
        return _reflavor(plan_text(request.get("text")), flavor)
    if action == "screencap":
        if set(request) - {"action"}:
            raise WhitelistError("E_ACTION_DISALLOWED",
                                 "screencap takes no arguments (no -d, no path)")
        return _reflavor(plan_screencap(), flavor)
    if action == "wm_size":
        if set(request) - {"action"}:
            raise WhitelistError("E_ACTION_DISALLOWED", "wm size takes no arguments")
        return _reflavor(plan_wm_size(), flavor)
    if action == "id":
        return _reflavor(plan_id(), flavor)
    raise WhitelistError("E_ACTION_UNKNOWN", f"action {action!r} is not whitelisted")


# ---------------------------------------------------------------------------
# su plumbing and parsing
# ---------------------------------------------------------------------------

def _seal(action: str, argv: tuple[str, ...], flavor: SuFlavor) -> CommandPlan:
    for tok in argv:
        if not SAFE_TOKEN_RE.match(tok):
            raise WhitelistError("E_TOKEN_UNSAFE", f"unsafe token {tok!r}")
    return _with_flavor(CommandPlan(action=action, argv=argv, su_argv=(), su_string=""), flavor)


def _with_flavor(plan: CommandPlan, flavor: SuFlavor) -> CommandPlan:
    su_string = " ".join(plan.argv)
    if flavor is SuFlavor.SU_C:
        su_argv: tuple[str, ...] = ("su", "-c", su_string)
    elif flavor is SuFlavor.SU_0_SH_C:
        su_argv = ("su", "0", "sh", "-c", su_string)
    else:
        su_argv = ("su", "0", *plan.argv)
    return CommandPlan(action=plan.action, argv=plan.argv, su_argv=su_argv,
                       su_string=su_string)


def _reflavor(plan: CommandPlan, flavor: SuFlavor) -> CommandPlan:
    return _with_flavor(plan, flavor)


def parse_su_id_output(stdout: str) -> bool:
    """True when `su -c id` output proves uid 0 (e.g. ``uid=0(root) ...``)."""
    return re.search(r"\buid=0\b", stdout or "") is not None


def parse_wm_size(stdout: str) -> tuple[int, int] | None:
    """Parse ``Physical size: WxH`` from `wm size`; None when absent."""
    m = re.search(r"Physical size:\s*(\d+)x(\d+)", stdout or "")
    if not m:
        return None
    w, h = int(m.group(1)), int(m.group(2))
    if not (1 <= w <= 7680 and 1 <= h <= 7680):
        return None
    return w, h


def classify_probe_failure(su_binary_present: bool) -> str:
    """Fallback reason when root detection fails (frozen enum values)."""
    return "root_not_granted" if su_binary_present else "root_unsupported"
