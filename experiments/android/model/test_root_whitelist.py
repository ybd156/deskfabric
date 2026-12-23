"""Unit tests for the frozen Android root whitelist model (ARCHITECTURE §5.2).

Run:  python -m unittest discover -s experiments/android/model -p "test_*.py" -v
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import root_whitelist as rw  # noqa: E402
from root_whitelist import (  # noqa: E402
    ACTION_FAILED,
    COMMAND_TIMEOUT_MS,
    INVALID_ACTION,
    KEYCODE_MAP,
    MODIFIER_CODES,
    PROBE_TIMEOUT_MS,
    ROOT_FAILURE_THRESHOLD,
    SAFE_TOKEN_RE,
    SUPPORTED_PROTOCOL_KEYS,
    WhitelistError,
    SuFlavor,
    build_root_command,
    classify_probe_failure,
    encode_root_text,
    parse_su_id_output,
    parse_wm_size,
    plan_id,
    plan_keyevent,
    plan_roll,
    plan_screencap,
    plan_swipe,
    plan_tap,
    plan_text,
    plan_wm_size,
)


class PlanBasics(unittest.TestCase):
    def test_probe_is_exactly_su_c_id(self):
        p = plan_id()
        self.assertEqual(p.su_argv, ("su", "-c", "id"))
        self.assertEqual(p.action, "id")

    def test_wm_size_and_screencap(self):
        self.assertEqual(plan_wm_size().su_argv, ("su", "-c", "wm size"))
        self.assertEqual(plan_screencap().su_argv, ("su", "-c", "screencap -p"))

    def test_timeout_and_threshold_constants(self):
        self.assertEqual(PROBE_TIMEOUT_MS, 5000)
        self.assertEqual(COMMAND_TIMEOUT_MS, 3000)
        self.assertEqual(ROOT_FAILURE_THRESHOLD, 3)

    def test_command_plans_use_only_safe_tokens(self):
        plans = [
            plan_id(), plan_wm_size(), plan_screencap(),
            plan_tap(0, 0, screen_w=1080, screen_h=2400),
            plan_tap(1079, 2399, screen_w=1080, screen_h=2400),
            plan_swipe(10, 20, 30, 40, 50, screen_w=1080, screen_h=2400),
            plan_roll(-20, 20),
            plan_keyevent("DpadCenter"),
            plan_text("hello world.%-_ 123"),
        ]
        for p in plans:
            with self.subTest(action=p.action):
                for tok in p.argv:
                    self.assertRegex(tok, SAFE_TOKEN_RE)
                self.assertEqual(p.su_argv, ("su", "-c", p.su_string))
                self.assertEqual(p.su_string, " ".join(p.argv))


class TapAndSwipe(unittest.TestCase):
    def test_tap_edges(self):
        self.assertEqual(plan_tap(0, 0, screen_w=1080, screen_h=2400).su_string,
                         "input tap 0 0")
        self.assertEqual(plan_tap(1079, 2399, screen_w=1080, screen_h=2400).su_string,
                         "input tap 1079 2399")

    def test_tap_out_of_range(self):
        for x, y in ((1080, 0), (0, 2400), (-1, 0), (0, -1)):
            with self.subTest(x=x, y=y):
                with self.assertRaises(WhitelistError) as cm:
                    plan_tap(x, y, screen_w=1080, screen_h=2400)
                self.assertEqual(cm.exception.code, "E_ARG_RANGE")
                self.assertEqual(cm.exception.protocol, INVALID_ACTION)

    def test_tap_rejects_non_integers(self):
        for x in ("1; id", "10", 1.5, True, None, "0x10", "10 20"):
            with self.subTest(x=x):
                with self.assertRaises(WhitelistError) as cm:
                    plan_tap(x, 0, screen_w=1080, screen_h=2400)
                self.assertEqual(cm.exception.code, "E_ARG_TYPE")

    def test_swipe_defaults_and_bounds(self):
        p = plan_swipe(1, 2, 3, 4, screen_w=1080, screen_h=2400)
        self.assertEqual(p.su_string, "input swipe 1 2 3 4 300")
        self.assertEqual(plan_swipe(1, 2, 3, 4, 50, screen_w=1080, screen_h=2400).su_string,
                         "input swipe 1 2 3 4 50")
        self.assertEqual(plan_swipe(1, 2, 3, 4, 3000, screen_w=1080, screen_h=2400).su_string,
                         "input swipe 1 2 3 4 3000")

    def test_swipe_duration_out_of_range(self):
        for ms in (49, 0, -1, 3001, 10_000):
            with self.subTest(ms=ms):
                with self.assertRaises(WhitelistError) as cm:
                    plan_swipe(1, 2, 3, 4, ms, screen_w=1080, screen_h=2400)
                self.assertEqual(cm.exception.code, "E_ARG_RANGE")

    def test_swipe_endpoint_out_of_range(self):
        with self.assertRaises(WhitelistError):
            plan_swipe(1, 2, 1080, 4, screen_w=1080, screen_h=2400)


class Roll(unittest.TestCase):
    def test_roll_bounds(self):
        self.assertEqual(plan_roll(-20, 20).su_string, "input roll -20 20")
        self.assertEqual(plan_roll(0, 1).su_string, "input roll 0 1")

    def test_roll_rejects_zero_and_out_of_range(self):
        for dx, dy in ((0, 0), (21, 0), (0, -21), (-21, 0)):
            with self.subTest(dx=dx, dy=dy):
                with self.assertRaises(WhitelistError) as cm:
                    plan_roll(dx, dy)
                self.assertEqual(cm.exception.code, "E_ARG_RANGE")


class Keyevent(unittest.TestCase):
    def test_protocol_key_set_is_complete(self):
        expected = {
            "Enter", "Escape", "Tab", "Backspace", "Delete", "Insert", "Home",
            "End", "PageUp", "PageDown", "ArrowUp", "ArrowDown", "ArrowLeft",
            "ArrowRight", "DpadUp", "DpadDown", "DpadLeft", "DpadRight",
            "DpadCenter", "Back", "Menu", "Space",
        } | {f"F{i}" for i in range(1, 13)}
        self.assertEqual(set(KEYCODE_MAP), expected)
        self.assertEqual(SUPPORTED_PROTOCOL_KEYS, frozenset(expected))

    def test_all_mapped_codes_produce_keycode_names(self):
        for code in KEYCODE_MAP:
            with self.subTest(code=code):
                p = plan_keyevent(code)
                self.assertEqual(p.su_string, f"input keyevent {KEYCODE_MAP[code][0]}")
                self.assertRegex(p.su_string, r"^input keyevent KEYCODE_[A-Z0-9_]+$")

    def test_raw_numbers_and_names_are_rejected(self):
        for bad in ("66", "KEYCODE_HOME", "home", "Enter;reboot", "Enter ",
                    "Ctrl", "", None, 66):
            with self.subTest(bad=bad):
                with self.assertRaises(WhitelistError) as cm:
                    plan_keyevent(bad)
                self.assertEqual(cm.exception.protocol, "UNSUPPORTED_ACTION")

    def test_non_press_actions_unsupported(self):
        for ka in ("down", "up"):
            with self.subTest(ka=ka):
                with self.assertRaises(WhitelistError) as cm:
                    plan_keyevent("Enter", key_action=ka)
                self.assertEqual(cm.exception.protocol, "UNSUPPORTED_ACTION")
        with self.assertRaises(WhitelistError) as cm:
            plan_keyevent("Enter", key_action="tap")
        self.assertEqual(cm.exception.protocol, INVALID_ACTION)

    def test_modifiers_unsupported_but_validated(self):
        with self.assertRaises(WhitelistError) as cm:
            plan_keyevent("Tab", modifiers=["ShiftLeft"])
        self.assertEqual(cm.exception.protocol, "UNSUPPORTED_ACTION")
        with self.assertRaises(WhitelistError) as cm:
            plan_keyevent("Tab", modifiers=["NotAModifier"])
        self.assertEqual(cm.exception.protocol, INVALID_ACTION)
        # more than four modifiers is invalid input
        with self.assertRaises(WhitelistError) as cm:
            plan_keyevent("Tab", modifiers=["ShiftLeft"] * 5)
        self.assertEqual(cm.exception.protocol, INVALID_ACTION)


class TextEncoding(unittest.TestCase):
    def test_spaces_become_percent_s(self):
        self.assertEqual(encode_root_text("hello world"), "hello%sworld")
        self.assertEqual(plan_text("hi there").su_string, "input text hi%sthere")

    def test_safe_ascii_symbols_pass(self):
        # Only [A-Za-z0-9_.%-] survives after space->%s; everything else in
        # 0x20..0x7E is rejected as E_TOKEN_UNSAFE (see next test).
        for s in ("abc", "A1_-.%", "100%", "v1.2.3", "a-b_c"):
            with self.subTest(s=s):
                self.assertEqual(encode_root_text(s), s)
        for s in ("a%sb", "x=1+2"):
            with self.subTest(s=s):
                with self.assertRaises(WhitelistError) as cm:
                    encode_root_text(s)
                self.assertEqual(cm.exception.protocol, "UNSUPPORTED_ACTION")

    def test_non_ascii_unsupported(self):
        for s in ("héllo", "中文", "🙂", "a\nb", "a\tb", "\x00", "\x7f"):
            with self.subTest(s=s):
                with self.assertRaises(WhitelistError) as cm:
                    encode_root_text(s)
                self.assertEqual(cm.exception.code, "E_TEXT_NON_ASCII")
                self.assertEqual(cm.exception.protocol, "UNSUPPORTED_ACTION")

    def test_shell_metacharacters_unsupported(self):
        for s in ("x;reboot", "$(id)", "`id`", "a|b", "a&b", "a>b", "a<b",
                  "a'b", 'a"b', "a\\b", "a(b)", "a{b}", "a*b", "a!b", "a~b",
                  "x=1+2", "a:b", "a[b]", "a#b"):
            with self.subTest(s=s):
                with self.assertRaises(WhitelistError) as cm:
                    encode_root_text(s)
                self.assertEqual(cm.exception.code, "E_TOKEN_UNSAFE")
                self.assertEqual(cm.exception.protocol, "UNSUPPORTED_ACTION")

    def test_literal_percent_s_is_ambiguous(self):
        with self.assertRaises(WhitelistError) as cm:
            encode_root_text("a%sb")
        self.assertEqual(cm.exception.code, "E_TEXT_AMBIGUOUS")

    def test_length_bounds(self):
        with self.assertRaises(WhitelistError):
            encode_root_text("")
        ok = encode_root_text("a" * 1024)
        self.assertEqual(len(ok), 1024)
        with self.assertRaises(WhitelistError):
            encode_root_text("a" * 1025)
        with self.assertRaises(WhitelistError):
            encode_root_text(None)
        # 4096 UTF-8 byte cap is implied by 1024 ASCII chars; still documented.
        with self.assertRaises(WhitelistError):
            encode_root_text("é" * 500)


class Planner(unittest.TestCase):
    def test_protocol_requests_map_to_whitelist(self):
        sw, sh = 1080, 2400
        cases = [
            ({"action": "tap", "x": 540, "y": 1200}, "input tap 540 1200"),
            ({"action": "swipe", "x1": 1, "y1": 2, "x2": 3, "y2": 4},
             "input swipe 1 2 3 4 300"),
            ({"action": "swipe", "x1": 1, "y1": 2, "x2": 3, "y2": 4, "duration_ms": 800},
             "input swipe 1 2 3 4 800"),
            ({"action": "roll", "dx": 0, "dy": -3}, "input roll 0 -3"),
            ({"action": "keyevent", "code": "Back"}, "input keyevent KEYCODE_BACK"),
            ({"action": "text", "text": "hi you"}, "input text hi%syou"),
            ({"action": "screencap"}, "screencap -p"),
            ({"action": "wm_size"}, "wm size"),
            ({"action": "id"}, "id"),
        ]
        for req, want in cases:
            with self.subTest(req=req):
                self.assertEqual(
                    build_root_command(req, screen_w=sw, screen_h=sh).su_string, want)

    def test_non_whitelisted_actions_rejected(self):
        for req in ({"action": "shell", "cmd": "ls"},
                    {"action": "sh", "argv": ["id"]},
                    {"action": "screencap", "path": "/sdcard/x.png"},
                    {"action": "screencap", "args": ["-d", "0"]},
                    {"action": "wm_size", "extra": 1},
                    {"action": "keyevent", "code": "Enter", "raw": 66},
                    {"action": "unknown"}):
            with self.subTest(req=req):
                with self.assertRaises(WhitelistError) as cm:
                    build_root_command(req, screen_w=1080, screen_h=2400)
                self.assertEqual(cm.exception.protocol, INVALID_ACTION)

    def test_compatibility_flavors(self):
        p = build_root_command({"action": "tap", "x": 1, "y": 2},
                               screen_w=1080, screen_h=2400, flavor=SuFlavor.SU_0_SH_C)
        self.assertEqual(p.su_argv, ("su", "0", "sh", "-c", "input tap 1 2"))
        p = build_root_command({"action": "tap", "x": 1, "y": 2},
                               screen_w=1080, screen_h=2400, flavor=SuFlavor.SU_0_ARGV)
        self.assertEqual(p.su_argv, ("su", "0", "input", "tap", "1", "2"))

    def test_error_protocol_codes_are_documented(self):
        self.assertEqual(ACTION_FAILED, "ACTION_FAILED")


class Parsing(unittest.TestCase):
    def test_su_id_parsing(self):
        self.assertTrue(parse_su_id_output(
            "uid=0(root) gid=0(root) groups=0(root) context=u:r:magisk:s0"))
        self.assertTrue(parse_su_id_output("uid=0"))
        self.assertTrue(parse_su_id_output("uid=0(root) uid=2000(shell)"))
        for bad in ("uid=2000(shell) gid=2000(shell)", "uid=10000", "uid=0x",
                    "xuid=0", "root", ""):
            with self.subTest(bad=bad):
                self.assertFalse(parse_su_id_output(bad))

    def test_wm_size_parsing(self):
        self.assertEqual(parse_wm_size("Physical size: 1080x2400\n"), (1080, 2400))
        self.assertEqual(
            parse_wm_size("Physical size: 1440x3120\nOverride size: 1080x2340\n"),
            (1440, 3120))
        for bad in ("Override size: 720x1600", "Physical size: 0x100",
                    "Physical size: 99999x10", "", "garbage"):
            with self.subTest(bad=bad):
                self.assertIsNone(parse_wm_size(bad))

    def test_probe_failure_classification(self):
        self.assertEqual(classify_probe_failure(True), "root_not_granted")
        self.assertEqual(classify_probe_failure(False), "root_unsupported")
        self.assertIn(classify_probe_failure(True),
                      ("root_not_granted", "root_unsupported"))


if __name__ == "__main__":
    unittest.main()
