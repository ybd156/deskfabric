"""Unit tests for the frozen BackendManager state machine model (ARCHITECTURE §5.5).

Run:  python -m unittest discover -s experiments/android/model -p "test_*.py" -v
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from backend_fsm import (  # noqa: E402
    ERROR_FORBIDDEN,
    ERROR_INVALID,
    FALLBACK_REASONS,
    BackendKind,
    BackendManager,
    Mode,
)
from backend_fsm import (  # noqa: E402
    EMIT_MODE_STATE,
    PROBE_ROOT,
    PROMPT_ENABLE_ACCESSIBILITY,
    RELEASE_MEDIA_PROJECTION,
    REQUEST_CAPTURE_CONSENT,
    SESSION_CLOSE,
    START_MEDIA_PROJECTION,
    START_ROOT_CAPTURE,
    STOP_ROOT_CAPTURE,
)


def mgr(**kw):
    return BackendManager(**kw)


class ProbeAndAuto(unittest.TestCase):
    def test_startup_probes_root_first(self):
        m = mgr()
        o = m.handle("STARTUP")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.actions, (PROBE_ROOT,))
        self.assertIsNone(o.fallback_reason)

    def test_probe_success_activates_root(self):
        m = mgr()
        m.handle("STARTUP")
        o = m.handle("ROOT_PROBE_RESULT", ok=True)
        self.assertEqual(o.active, BackendKind.ROOT)
        self.assertEqual(o.root_available, True)
        self.assertEqual(o.actions, (START_ROOT_CAPTURE,))
        self.assertIsNone(o.fallback_reason)
        self.assertNotIn(EMIT_MODE_STATE, o.actions)  # idle: no mode.state

    def test_stale_probe_result_is_ignored(self):
        m = mgr()
        o = m.handle("ROOT_PROBE_RESULT", ok=True)
        self.assertEqual(o.actions, ())
        self.assertEqual(o.active, BackendKind.NONE)

    def test_resolve_does_not_duplicate_pending_probe(self):
        m = mgr()
        m.handle("STARTUP")
        o = m.handle("RESOLVE")
        self.assertEqual(o.actions, ())

    def test_state_change_emits_mode_state_only_in_session(self):
        m = mgr(projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("ROOT_PROBE_RESULT", ok=False)
        self.assertNotIn(EMIT_MODE_STATE, o.actions)   # idle
        self.assertEqual(o.active, BackendKind.NONROOT)

        m2 = mgr(projection_authorized=True, a11y_enabled=True)
        m2.handle("STARTUP")
        m2.handle("START_SESSION")
        o2 = m2.handle("ROOT_PROBE_RESULT", ok=False)
        self.assertEqual(o2.actions, (START_MEDIA_PROJECTION, EMIT_MODE_STATE))
        self.assertEqual(o2.active, BackendKind.NONROOT)
        self.assertEqual(o2.fallback_reason, "root_not_granted")

    def test_root_probe_fail_without_nonroot_asks_for_permissions(self):
        m = mgr()
        m.handle("STARTUP")
        o = m.handle("ROOT_PROBE_RESULT", ok=False, reason="root_not_granted")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.fallback_reason, "root_not_granted")
        self.assertEqual(o.actions, (REQUEST_CAPTURE_CONSENT, PROMPT_ENABLE_ACCESSIBILITY))

    def test_root_probe_fail_with_a11y_only_asks_projection_only(self):
        m = mgr(a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("ROOT_PROBE_RESULT", ok=False)
        self.assertEqual(o.actions, (REQUEST_CAPTURE_CONSENT,))

    def test_permission_change_then_activates_nonroot(self):
        m = mgr()
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=False)
        m.handle("START_SESSION")
        o = m.handle("PERMISSION_CHANGED", projection_authorized=True, a11y_enabled=True)
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertEqual(o.fallback_reason, "root_not_granted")
        self.assertEqual(o.actions, (START_MEDIA_PROJECTION, EMIT_MODE_STATE))

    def test_projection_denied_sets_nonroot_permission_missing(self):
        m = mgr()
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=False)
        o = m.handle("PROJECTION_DENIED")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.fallback_reason, "nonroot_permission_missing")

    def test_session_start_while_probe_pending_only_probes(self):
        m = mgr(projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("START_SESSION")
        self.assertEqual(o.actions, ())
        self.assertEqual(o.active, BackendKind.NONE)

    def test_projection_grant_while_root_active_is_stored(self):
        m = mgr()
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        o = m.handle("PROJECTION_GRANTED")
        self.assertEqual(o.active, BackendKind.ROOT)
        self.assertEqual(o.actions, ())


class RequestedRoot(unittest.TestCase):
    def test_root_requested_success(self):
        m = mgr(requested=Mode.ROOT)
        m.handle("STARTUP")
        o = m.handle("ROOT_PROBE_RESULT", ok=True)
        self.assertEqual(o.active, BackendKind.ROOT)
        self.assertEqual(o.actions, (START_ROOT_CAPTURE,))

    def test_root_requested_granted_falls_back_to_nonroot(self):
        m = mgr(requested=Mode.ROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("ROOT_PROBE_RESULT", ok=False)
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertEqual(o.fallback_reason, "root_not_granted")
        self.assertEqual(o.actions, (START_MEDIA_PROJECTION,))

    def test_root_requested_unsupported_fallback_reason(self):
        m = mgr(requested=Mode.ROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("ROOT_PROBE_RESULT", ok=False, reason="root_unsupported")
        self.assertEqual(o.fallback_reason, "root_unsupported")
        self.assertIn(o.fallback_reason, FALLBACK_REASONS)
        self.assertEqual(o.active, BackendKind.NONROOT)

    def test_root_requested_without_grant_stays_none_with_root_reason(self):
        m = mgr(requested=Mode.ROOT)
        m.handle("STARTUP")
        o = m.handle("ROOT_PROBE_RESULT", ok=False)
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.fallback_reason, "root_not_granted")
        self.assertEqual(o.actions, (REQUEST_CAPTURE_CONSENT, PROMPT_ENABLE_ACCESSIBILITY))

    def test_root_requested_projection_denied_reports_permission_missing(self):
        m = mgr(requested=Mode.ROOT)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=False)
        o = m.handle("PROJECTION_DENIED")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.fallback_reason, "nonroot_permission_missing")


class RequestedNonroot(unittest.TestCase):
    def test_nonroot_not_ready(self):
        m = mgr(requested=Mode.NONROOT)
        o = m.handle("STARTUP")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.fallback_reason, "nonroot_permission_missing")
        self.assertEqual(o.actions, (REQUEST_CAPTURE_CONSENT, PROMPT_ENABLE_ACCESSIBILITY))
        self.assertIsNone(o.root_available)   # root is never probed

    def test_nonroot_granted_activates(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        o = m.handle("STARTUP")
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertIsNone(o.fallback_reason)
        self.assertEqual(o.actions, (START_MEDIA_PROJECTION,))

    def test_nonroot_starts_with_capture_only_then_a11y(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True)
        o = m.handle("STARTUP")
        # capture works with projection alone; a11y is prompted but not required
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertEqual(o.actions, (START_MEDIA_PROJECTION, PROMPT_ENABLE_ACCESSIBILITY))
        self.assertIsNone(o.fallback_reason)
        m.handle("START_SESSION")
        o = m.handle("PERMISSION_CHANGED", a11y_enabled=True)
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertEqual(o.actions, (EMIT_MODE_STATE,))

    def test_a11y_loss_keeps_capture_running(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("START_SESSION")
        o = m.handle("PERMISSION_CHANGED", a11y_enabled=False)
        self.assertEqual(o.active, BackendKind.NONROOT)
        # capture is unaffected; the host is prompted to re-enable a11y input
        self.assertEqual(o.actions, (PROMPT_ENABLE_ACCESSIBILITY, EMIT_MODE_STATE))
        caps = m._capabilities()
        self.assertEqual(caps["input"]["pointer"], [])
        self.assertEqual(caps["capture"]["backend"], "media_projection")

    def test_projection_granted_after_request(self):
        m = mgr(requested=Mode.NONROOT)
        m.handle("STARTUP")
        o = m.handle("PROJECTION_GRANTED")
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertIsNone(o.fallback_reason)
        self.assertEqual(o.actions, (START_MEDIA_PROJECTION,))

    def test_resolve_reasks_missing_permissions(self):
        m = mgr(requested=Mode.NONROOT)
        m.handle("STARTUP")
        m.handle("PROJECTION_GRANTED")
        o = m.handle("RESOLVE")
        self.assertEqual(o.actions, (PROMPT_ENABLE_ACCESSIBILITY,))

    def test_nonroot_has_no_root_probe_startup(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("RESOLVE")
        self.assertEqual(o.actions, ())
        self.assertIsNone(o.root_available)


class RuntimeFailure(unittest.TestCase):
    def test_three_consecutive_failures_fall_back_to_none(self):
        m = mgr(requested=Mode.AUTO)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        m.handle("START_SESSION")
        o1 = m.handle("ROOT_CMD_FAILED")
        o2 = m.handle("ROOT_CMD_FAILED")
        self.assertEqual((o1.root_fail_count, o2.root_fail_count), (1, 2))
        self.assertEqual(o1.actions, ())
        self.assertEqual(o2.actions, ())
        self.assertEqual(o2.active, BackendKind.ROOT)

        o3 = m.handle("ROOT_CMD_FAILED")
        self.assertEqual(o3.active, BackendKind.NONE)
        self.assertEqual(o3.fallback_reason, "root_command_failed")
        self.assertEqual(o3.root_fail_count, 0)
        self.assertEqual(o3.actions, (STOP_ROOT_CAPTURE, REQUEST_CAPTURE_CONSENT,
                                      PROMPT_ENABLE_ACCESSIBILITY, EMIT_MODE_STATE))
        self.assertEqual(o3.session_close_reason, None)

    def test_success_resets_failure_counter(self):
        m = mgr(requested=Mode.AUTO)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        m.handle("ROOT_CMD_FAILED")
        m.handle("ROOT_CMD_FAILED")
        m.handle("ROOT_CMD_OK")
        self.assertEqual(m.root_fail_count, 0)
        m.handle("ROOT_CMD_FAILED")
        o = m.handle("ROOT_CMD_FAILED")
        self.assertEqual(o.active, BackendKind.ROOT)
        self.assertEqual(o.root_fail_count, 2)

    def test_failures_ignored_when_root_not_active(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("START_SESSION")
        for _ in range(5):
            o = m.handle("ROOT_CMD_FAILED")
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertEqual(o.root_fail_count, 0)
        self.assertEqual(o.actions, ())

    def test_runtime_failure_with_nonroot_ready(self):
        m = mgr(requested=Mode.AUTO, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        m.handle("START_SESSION")
        for _ in range(3):
            o = m.handle("ROOT_CMD_FAILED")
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertEqual(o.fallback_reason, "root_command_failed")
        self.assertEqual(o.actions, (STOP_ROOT_CAPTURE, START_MEDIA_PROJECTION,
                                      EMIT_MODE_STATE))

    def test_fallback_reason_sticks_until_mode_set(self):
        m = mgr(requested=Mode.AUTO, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        for _ in range(3):
            m.handle("ROOT_CMD_FAILED")
        # further permission events do not silently promote back to root
        o = m.handle("PERMISSION_CHANGED", a11y_enabled=False)
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertEqual(o.fallback_reason, "root_command_failed")
        o = m.handle("PERMISSION_CHANGED", a11y_enabled=True)
        self.assertEqual(o.fallback_reason, "root_command_failed")

    def test_root_lost_is_immediate_fallback(self):
        m = mgr(requested=Mode.AUTO, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        m.handle("START_SESSION")
        o = m.handle("ROOT_LOST")
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertEqual(o.fallback_reason, "root_command_failed")
        self.assertEqual(o.actions, (STOP_ROOT_CAPTURE, START_MEDIA_PROJECTION,
                                      EMIT_MODE_STATE))

    def test_root_lost_ignored_when_not_root(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("ROOT_LOST")
        self.assertEqual(o.actions, ())
        self.assertEqual(o.active, BackendKind.NONROOT)


class ProjectionLoss(unittest.TestCase):
    def test_projection_stop_in_session_closes_session(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("START_SESSION")
        o = m.handle("PROJECTION_STOPPED")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.fallback_reason, "nonroot_permission_missing")
        self.assertEqual(o.session_close_reason, "backend_lost")
        self.assertFalse(o.in_session)
        self.assertEqual(o.actions, (EMIT_MODE_STATE, SESSION_CLOSE))

    def test_projection_stop_idle_no_session_close(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("PROJECTION_STOPPED")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.session_close_reason, None)
        self.assertEqual(o.actions, ())
        self.assertFalse(o.in_session)

    def test_projection_stop_ignored_when_root_active(self):
        m = mgr(requested=Mode.AUTO)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        m.handle("START_SESSION")
        o = m.handle("PROJECTION_STOPPED")
        self.assertEqual(o.active, BackendKind.ROOT)
        self.assertEqual(o.actions, ())

    def test_permission_changed_projection_false_loss(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("START_SESSION")
        o = m.handle("PERMISSION_CHANGED", projection_authorized=False)
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.session_close_reason, "backend_lost")
        self.assertEqual(o.actions, (EMIT_MODE_STATE, SESSION_CLOSE))

    def test_projection_stop_then_regrant_after_denial_flow(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("START_SESSION")
        m.handle("PROJECTION_STOPPED")
        o = m.handle("RESOLVE")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.actions, (REQUEST_CAPTURE_CONSENT,))
        o = m.handle("PROJECTION_GRANTED")
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertIsNone(o.fallback_reason)
        self.assertNotIn(SESSION_CLOSE, o.actions)


class ModeSet(unittest.TestCase):
    def test_remote_rejected_when_policy_false(self):
        m = mgr(remote_switch_allowed=False)
        m.handle("STARTUP")
        o = m.handle("MODE_SET", mode="nonroot", remote=True)
        self.assertEqual(o.error, ERROR_FORBIDDEN)
        self.assertEqual(o.requested, Mode.AUTO)
        self.assertEqual(o.actions, (EMIT_MODE_STATE,))
        self.assertEqual(o.active, BackendKind.NONE)

    def test_local_allowed_even_when_remote_policy_false(self):
        m = mgr(remote_switch_allowed=False, projection_authorized=True, a11y_enabled=True)
        o = m.handle("MODE_SET", mode="nonroot", remote=False)
        self.assertIsNone(o.error)
        self.assertEqual(o.requested, Mode.NONROOT)
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertIn(EMIT_MODE_STATE, o.actions)

    def test_remote_allowed_by_default(self):
        m = mgr(projection_authorized=True, a11y_enabled=True)
        o = m.handle("MODE_SET", mode="nonroot", remote=True)
        self.assertIsNone(o.error)
        self.assertEqual(o.active, BackendKind.NONROOT)

    def test_invalid_mode(self):
        m = mgr()
        o = m.handle("MODE_SET", mode="turbo")
        self.assertEqual(o.error, ERROR_INVALID)
        self.assertEqual(o.actions, (EMIT_MODE_STATE,))

    def test_same_mode_answers_once_without_side_effects(self):
        m = mgr(requested=Mode.AUTO)
        o = m.handle("MODE_SET", mode="auto")
        self.assertIsNone(o.error)
        self.assertEqual(o.actions, (EMIT_MODE_STATE,))
        self.assertEqual(o.requested, Mode.AUTO)
        self.assertIsNone(o.root_available)

    def test_auto_to_root_while_root_active_keeps_backend(self):
        m = mgr(requested=Mode.AUTO)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        o = m.handle("MODE_SET", mode="root")
        self.assertEqual(o.requested, Mode.ROOT)
        self.assertEqual(o.active, BackendKind.ROOT)
        self.assertEqual(o.actions, (EMIT_MODE_STATE,))

    def test_root_to_nonroot_with_ready_permissions(self):
        m = mgr(requested=Mode.ROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        o = m.handle("MODE_SET", mode="nonroot")
        self.assertEqual(o.active, BackendKind.NONROOT)
        self.assertIsNone(o.fallback_reason)
        self.assertEqual(o.actions, (STOP_ROOT_CAPTURE, START_MEDIA_PROJECTION,
                                      EMIT_MODE_STATE))

    def test_root_to_nonroot_without_permissions(self):
        m = mgr(requested=Mode.ROOT)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        o = m.handle("MODE_SET", mode="nonroot")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.fallback_reason, "nonroot_permission_missing")
        self.assertEqual(o.actions, (STOP_ROOT_CAPTURE, REQUEST_CAPTURE_CONSENT,
                                      PROMPT_ENABLE_ACCESSIBILITY, EMIT_MODE_STATE))

    def test_nonroot_to_root_reprobes_after_teardown(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("START_SESSION")
        o = m.handle("MODE_SET", mode="root")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertIsNone(o.root_available)
        self.assertEqual(o.actions, (RELEASE_MEDIA_PROJECTION, PROBE_ROOT, EMIT_MODE_STATE))
        o = m.handle("ROOT_PROBE_RESULT", ok=True)
        self.assertEqual(o.active, BackendKind.ROOT)
        self.assertEqual(o.actions, (START_ROOT_CAPTURE, EMIT_MODE_STATE))
        self.assertEqual(o.root_available, True)

    def test_mode_set_root_after_runtime_failure_resets_and_reprobes(self):
        m = mgr(requested=Mode.AUTO, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        for _ in range(3):
            m.handle("ROOT_CMD_FAILED")
        self.assertEqual(m.active, BackendKind.NONROOT)
        o = m.handle("MODE_SET", mode="root")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertEqual(o.actions, (RELEASE_MEDIA_PROJECTION, PROBE_ROOT, EMIT_MODE_STATE))
        self.assertIsNone(o.root_available)

    def test_nonroot_never_probes_root(self):
        m = mgr(requested=Mode.AUTO, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        m.handle("MODE_SET", mode="nonroot")
        o = m.handle("MODE_SET", mode="nonroot")  # same mode: no-op
        self.assertEqual(o.actions, (EMIT_MODE_STATE,))
        o = m.handle("RESOLVE")
        self.assertEqual(o.actions, ())
        self.assertEqual(o.active, BackendKind.NONROOT)

    def test_back_to_auto_prefers_root_after_probe(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        o = m.handle("MODE_SET", mode="auto")
        self.assertEqual(o.active, BackendKind.NONE)
        self.assertIn(PROBE_ROOT, o.actions)
        o = m.handle("ROOT_PROBE_RESULT", ok=True)
        self.assertEqual(o.active, BackendKind.ROOT)
        self.assertIsNone(o.fallback_reason)


class Capabilities(unittest.TestCase):
    def test_root_capabilities(self):
        m = mgr(requested=Mode.ROOT)
        m.handle("STARTUP")
        m.handle("ROOT_PROBE_RESULT", ok=True)
        c = m._capabilities()
        self.assertEqual(set(c), {"backend", "capture", "input"})
        self.assertEqual(c["backend"]["active"], "root")
        self.assertEqual(c["backend"]["requested"], "root")
        self.assertTrue(c["backend"]["root_available"])
        self.assertIsNone(c["backend"]["fallback_reason"])
        self.assertTrue(c["backend"]["remote_switch_allowed"])
        self.assertEqual(c["capture"]["backend"], "root_screencap")
        self.assertTrue(c["capture"]["secure_content_black"])
        self.assertEqual(c["input"]["key_injection"], "root_input")
        self.assertEqual(c["input"]["text"], "root_input")
        self.assertEqual(c["input"]["pointer"], ["click", "scroll", "drag"])
        for k in ("DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter",
                  "Back", "Home", "Menu", "Enter", "F1", "F12", "ArrowUp"):
            self.assertIn(k, c["input"]["keys"])
        self.assertEqual(len(c["input"]["keys"]), 32)

    def test_nonroot_capabilities_with_and_without_a11y(self):
        m = mgr(requested=Mode.NONROOT, projection_authorized=True, a11y_enabled=True)
        m.handle("STARTUP")
        c = m._capabilities()
        self.assertEqual(c["backend"]["active"], "nonroot")
        self.assertFalse(c["backend"]["root_available"])
        self.assertEqual(c["capture"]["backend"], "media_projection")
        self.assertEqual(c["input"]["key_injection"], "accessibility_nodes")
        self.assertEqual(c["input"]["text"], "accessibility")
        self.assertEqual(set(c["input"]["keys"]),
                         {"DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter",
                          "Back", "Home", "Enter"})
        self.assertEqual(c["input"]["pointer"], ["click", "scroll", "drag"])

        m.handle("PERMISSION_CHANGED", a11y_enabled=False)
        c = m._capabilities()
        self.assertEqual(c["input"]["pointer"], [])
        self.assertEqual(c["input"]["keys"], [])
        self.assertEqual(c["input"]["key_injection"], "none")
        self.assertEqual(c["input"]["text"], "none")
        self.assertEqual(c["capture"]["backend"], "media_projection")

    def test_none_capabilities(self):
        m = mgr()
        c = m._capabilities()
        self.assertEqual(c["backend"]["active"], "none")
        self.assertEqual(c["capture"]["backend"], "none")
        self.assertEqual(c["input"]["key_injection"], "none")
        self.assertEqual(c["input"]["pointer"], [])

    def test_capabilities_only_use_protocol_enum_values(self):
        for mode, proj, a11y in ((Mode.AUTO, False, False), (Mode.NONROOT, True, True),
                                 (Mode.ROOT, True, True), (Mode.AUTO, True, False)):
            m = mgr(requested=mode, projection_authorized=proj, a11y_enabled=a11y)
            m.handle("STARTUP")
            m.handle("ROOT_PROBE_RESULT", ok=(mode is Mode.ROOT))
            c = m._capabilities()
            self.assertIn(c["backend"]["requested"], ("auto", "root", "nonroot"))
            self.assertIn(c["backend"]["active"], ("root", "nonroot", "none"))
            self.assertTrue(c["backend"]["fallback_reason"] is None
                            or c["backend"]["fallback_reason"] in FALLBACK_REASONS)
            self.assertIn(c["input"]["key_injection"],
                          ("sendinput", "root_input", "accessibility_nodes",
                           "network_adb", "none"))


class FailureMatrix(unittest.TestCase):
    """Every (requested, root_available, ready) combination resolves as frozen."""

    def test_matrix(self):
        table = [
            # requested, root_ok, proj,  a11y, active,   fallback
            (Mode.AUTO,   True,  False, False, "root",   None),
            (Mode.AUTO,   True,  True,  True,  "root",   None),
            (Mode.AUTO,   False, True,  True,  "nonroot", "root_not_granted"),
            (Mode.AUTO,   False, False, False, "none",   "root_not_granted"),
            (Mode.ROOT,   True,  False, False, "root",   None),
            (Mode.ROOT,   False, True,  True,  "nonroot", "root_not_granted"),
            (Mode.ROOT,   False, False, False, "none",   "root_not_granted"),
            (Mode.NONROOT, None, True,  True,  "nonroot", None),
            (Mode.NONROOT, None, True,  False, "nonroot", None),
            (Mode.NONROOT, None, False, False, "none",   "nonroot_permission_missing"),
            (Mode.NONROOT, None, False, True,  "none",   "nonroot_permission_missing"),
        ]
        for req, root_ok, proj, a11y, active, fb in table:
            with self.subTest(req=req, root_ok=root_ok, proj=proj, a11y=a11y):
                m = mgr(requested=req, projection_authorized=proj, a11y_enabled=a11y)
                m.handle("STARTUP")
                o = m.handle("ROOT_PROBE_RESULT", ok=bool(root_ok))
                self.assertEqual(o.active.value, active)
                self.assertEqual(o.fallback_reason, fb)


if __name__ == "__main__":
    unittest.main()
