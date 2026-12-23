"""Executable reference model of the frozen BackendManager state machine.

Source of truth: docs/ARCHITECTURE.md §5.5 (frozen) + PROTOCOL §5.5/§11.3.
The model is deterministic and I/O-free so that the Kotlin implementation in
agents/android/core/ (t9/t10) can be checked against the same rules.

Frozen state (ARCHITECTURE §5.5)
--------------------------------
* ``requested ∈ {AUTO, ROOT, NONROOT}``
* ``active ∈ {ROOT, NONROOT, NONE}``
* ``fallback_reason ∈ {None, root_not_granted, root_unsupported,
  root_command_failed, nonroot_permission_missing, policy_disabled}``

Resolution rules encoded
------------------------
1. requested=ROOT: root available → ROOT; else try NONROOT (ready → NONROOT +
   root_not_granted/root_unsupported; not ready → NONE + that same root reason).
2. requested=NONROOT: nonroot ready → NONROOT; else NONE +
   nonroot_permission_missing.
3. requested=AUTO: root available → ROOT first; else / on failure → NONROOT.
4. Any runtime ROOT failure (3 consecutive whitelist failures, su invalid,
   permission lost) → try NONROOT: ready → NONROOT + root_command_failed;
   not ready → NONE + root_command_failed.
5. NONROOT capture authorization revoked (MediaProjection.Callback.onStop) →
   active=NONE, mode.state, and session.close{reason:"backend_lost"} when in a
   session.
6. remote_switch_allowed=false + controller mode.set → error FORBIDDEN, no
   state change.

Implementation note — RULED by architect (t3, 2026-12-23; ARCHITECTURE §10 R9)
------------------------------------------------------------------------------
"nonroot ready" is modelled as ``projection_authorized`` (capture is the
defining capability of a remote-desktop session). Accessibility being enabled
only affects the *input* capabilities reported; losing it does not tear down an
ongoing capture. Rule 2 was reworded accordingly in ARCHITECTURE §5.5 and
PROTOCOL §11.3: with projection authorized but a11y disabled, active is still
NONROOT (view-only) and capabilities.input is pointer=[] / keys=[] /
key_injection="none" / text="none". ``a11y_enabled`` stays a separate flag so
the model can report those capabilities.

Also: every state change produces a mode.state only while in a session, except
mode.set, which always answers with exactly one mode.state (success, fallback
or FORBIDDEN).
"""

from __future__ import annotations

from dataclasses import dataclass
from enum import Enum


class Mode(str, Enum):
    AUTO = "auto"
    ROOT = "root"
    NONROOT = "nonroot"


class BackendKind(str, Enum):
    ROOT = "root"
    NONROOT = "nonroot"
    NONE = "none"


FALLBACK_REASONS = (
    "root_not_granted",
    "root_unsupported",
    "root_command_failed",
    "nonroot_permission_missing",
    "policy_disabled",
)

# Action vocabulary returned to the host shell (who actually performs them).
PROBE_ROOT = "probe_root"                              # `su -c id`, 5 s timeout
START_ROOT_CAPTURE = "start_root_capture"            # screencap -p loop
STOP_ROOT_CAPTURE = "stop_root_capture"
REQUEST_CAPTURE_CONSENT = "request_capture_consent"  # MediaProjection consent dialog
START_MEDIA_PROJECTION = "start_media_projection"    # startForeground + getMediaProjection
RELEASE_MEDIA_PROJECTION = "release_media_projection"
PROMPT_ENABLE_ACCESSIBILITY = "prompt_enable_accessibility"
EMIT_MODE_STATE = "emit_mode_state"                  # mode.state + capabilities
SESSION_CLOSE = "session_close"                      # reason backend_lost

ROOT_FAILURE_THRESHOLD = 3
ERROR_FORBIDDEN = "FORBIDDEN"
ERROR_INVALID = "INVALID_ACTION"


@dataclass(frozen=True)
class Outcome:
    requested: Mode
    active: BackendKind
    root_available: bool | None
    fallback_reason: str | None
    root_fail_count: int
    in_session: bool
    actions: tuple[str, ...]
    error: str | None = None
    session_close_reason: str | None = None


def _add(actions: list[str], action: str) -> None:
    if action not in actions:
        actions.append(action)


class BackendManager:
    """Single-threaded state machine; call ``handle(event, **payload)``."""

    def __init__(
        self,
        requested: Mode = Mode.AUTO,
        *,
        remote_switch_allowed: bool = True,
        a11y_enabled: bool = False,
        projection_authorized: bool = False,
    ) -> None:
        self.requested = requested
        self.active = BackendKind.NONE
        self.root_available: bool | None = None   # None = not probed yet
        self.root_probe_reason: str | None = None
        self.projection_authorized = projection_authorized
        self.a11y_enabled = a11y_enabled
        self.remote_switch_allowed = remote_switch_allowed
        self.fallback_reason: str | None = None
        self.root_fail_count = 0
        self.in_session = False

        self._root_runtime_failed = False
        self._probe_pending = False
        self._asked_consent = False
        self._asked_a11y = False

    # ------------------------------------------------------------------ views
    @property
    def nonroot_ready(self) -> bool:
        return self.projection_authorized

    def _capabilities(self) -> dict:
        """PROTOCOL §5.5 capabilities derived from the current state (for tests)."""
        active = self.active.value
        if self.active is BackendKind.ROOT:
            capture = {"backend": "root_screencap", "max_fps": 15, "max_long_edge": 1280,
                       "secure_content_black": True}
            keys = ["DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Back",
                    "Home", "Menu", "Enter", "Escape", "Tab", "Space", "Backspace",
                    "Delete", "PageUp", "PageDown", "ArrowUp", "ArrowDown",
                    "ArrowLeft", "ArrowRight"] + [f"F{i}" for i in range(1, 13)]
            inp = {"pointer": ["click", "scroll", "drag"], "keys": keys,
                   "key_injection": "root_input", "text": "root_input"}
        elif self.active is BackendKind.NONROOT:
            capture = {"backend": "media_projection", "max_fps": 15, "max_long_edge": 1280,
                       "secure_content_black": True}
            if self.a11y_enabled:
                inp = {"pointer": ["click", "scroll", "drag"],
                       "keys": ["DpadUp", "DpadDown", "DpadLeft", "DpadRight",
                                "DpadCenter", "Back", "Home", "Enter"],
                       "key_injection": "accessibility_nodes", "text": "accessibility"}
            else:
                inp = {"pointer": [], "keys": [], "key_injection": "none", "text": "none"}
        else:
            capture = {"backend": "none", "max_fps": 0, "max_long_edge": 0,
                       "secure_content_black": False}
            inp = {"pointer": [], "keys": [], "key_injection": "none", "text": "none"}
        return {
            "backend": {
                "requested": self.requested.value,
                "active": active,
                "root_available": bool(self.root_available),
                "fallback_reason": self.fallback_reason,
                "remote_switch_allowed": self.remote_switch_allowed,
            },
            "capture": capture,
            "input": inp,
        }

    # ----------------------------------------------------------- transitions
    def _activate(self, new: BackendKind, actions: list[str]) -> bool:
        old = self.active
        if old is new:
            return False
        if old is BackendKind.ROOT and new is not BackendKind.ROOT:
            _add(actions, STOP_ROOT_CAPTURE)
            self.root_fail_count = 0
        if old is BackendKind.NONROOT and new is not BackendKind.NONROOT:
            _add(actions, RELEASE_MEDIA_PROJECTION)
            self.projection_authorized = False
            self._asked_consent = False
        self.active = new
        if new is BackendKind.ROOT:
            _add(actions, START_ROOT_CAPTURE)
        elif new is BackendKind.NONROOT:
            _add(actions, START_MEDIA_PROJECTION)
        return True

    def _request_probe(self, actions: list[str]) -> None:
        if not self._probe_pending:
            self._probe_pending = True
            _add(actions, PROBE_ROOT)

    def _root_reason(self) -> str:
        if self._root_runtime_failed:
            return "root_command_failed"
        return self.root_probe_reason or "root_not_granted"

    def _to_nonroot(self, actions: list[str], root_reason: str | None,
                    none_reason: str | None) -> bool:
        """Resolve towards the non-root backend.

        ``root_reason`` is the fallback_reason when root was attempted and
        unusable; ``none_reason`` is used for requested=NONROOT when nothing was
        granted. Returns True when managed state changed.
        """
        if self.nonroot_ready:
            changed = self._activate(BackendKind.NONROOT, actions)
            if self.fallback_reason != root_reason:
                self.fallback_reason = root_reason
                changed = True
            self._asked_consent = False
            # Accessibility is optional for capture but needed for input.
            if not self.a11y_enabled and not self._asked_a11y:
                _add(actions, PROMPT_ENABLE_ACCESSIBILITY)
                self._asked_a11y = True
            return changed

        changed = self._activate(BackendKind.NONE, actions)
        target = root_reason if root_reason is not None else none_reason
        if self.fallback_reason != target:
            self.fallback_reason = target
            changed = True
        if not self._asked_consent:
            _add(actions, REQUEST_CAPTURE_CONSENT)
            self._asked_consent = True
        if not self.a11y_enabled and not self._asked_a11y:
            _add(actions, PROMPT_ENABLE_ACCESSIBILITY)
            self._asked_a11y = True
        return changed

    def _resolve(self, actions: list[str]) -> bool:
        if self.requested is Mode.NONROOT:
            return self._to_nonroot(actions, None, "nonroot_permission_missing")

        if self.root_available is None and not self._root_runtime_failed:
            self._request_probe(actions)
            return False

        if self.root_available and not self._root_runtime_failed:
            changed = self._activate(BackendKind.ROOT, actions)
            if self.fallback_reason is not None:
                self.fallback_reason = None
                changed = True
            return changed

        reason = self._root_reason()
        return self._to_nonroot(actions, reason, reason)

    def _root_runtime_failure(self, actions: list[str]) -> None:
        """Rule 4: root failed at runtime → stop it and try non-root."""
        self._root_runtime_failed = True
        self._activate(BackendKind.NONE, actions)      # emits STOP_ROOT_CAPTURE
        self.root_fail_count = 0
        self.fallback_reason = "root_command_failed"
        self._asked_consent = False
        self._asked_a11y = False
        if self.nonroot_ready:
            self._activate(BackendKind.NONROOT, actions)
        else:
            _add(actions, REQUEST_CAPTURE_CONSENT)
            self._asked_consent = True
            if not self.a11y_enabled:
                _add(actions, PROMPT_ENABLE_ACCESSIBILITY)
                self._asked_a11y = True

    def _projection_lost(self, actions: list[str]) -> None:
        """Rule 5: MediaProjection revoked while NONROOT is active."""
        self.projection_authorized = False
        self._asked_consent = False
        self.active = BackendKind.NONE               # already stopped upstream
        self.fallback_reason = "nonroot_permission_missing"

    # ------------------------------------------------------------------ events
    def handle(self, event: str, **payload) -> Outcome:
        actions: list[str] = []
        changed = False
        force_emit = False
        error: str | None = None
        close_reason: str | None = None

        if event in ("STARTUP", "RESOLVE"):
            if event == "RESOLVE":
                self._asked_consent = False
                self._asked_a11y = False
            changed = self._resolve(actions)

        elif event == "ROOT_PROBE_RESULT":
            if self._probe_pending:
                self._probe_pending = False
                ok = bool(payload.get("ok"))
                self.root_available = ok
                self.root_probe_reason = None if ok else (
                    payload.get("reason") or "root_not_granted")
                changed = True
                self._resolve(actions)

        elif event == "ROOT_CMD_OK":
            self.root_fail_count = 0

        elif event == "ROOT_CMD_FAILED":
            if self.active is BackendKind.ROOT:
                self.root_fail_count += 1
                if self.root_fail_count >= ROOT_FAILURE_THRESHOLD:
                    self._root_runtime_failure(actions)
                    changed = True

        elif event == "ROOT_LOST":
            if self.active is BackendKind.ROOT:
                self._root_runtime_failure(actions)
                changed = True

        elif event == "PROJECTION_GRANTED":
            self.projection_authorized = True
            self._asked_consent = False
            if self.active is not BackendKind.ROOT:
                changed = True
                self._resolve(actions)

        elif event == "PROJECTION_DENIED":
            self.projection_authorized = False
            self._asked_consent = False
            if self.active is BackendKind.NONE:
                if self.fallback_reason != "nonroot_permission_missing":
                    self.fallback_reason = "nonroot_permission_missing"
                    changed = True

        elif event == "PROJECTION_STOPPED":
            if self.active is BackendKind.NONROOT:
                self._projection_lost(actions)
                changed = True
                if self.in_session:
                    close_reason = "backend_lost"

        elif event == "PERMISSION_CHANGED":
            flags_changed = False
            if "projection_authorized" in payload:
                new = bool(payload["projection_authorized"])
                if new != self.projection_authorized:
                    self.projection_authorized = new
                    flags_changed = True
                    if new:
                        self._asked_consent = False
            if "a11y_enabled" in payload:
                new = bool(payload["a11y_enabled"])
                if new != self.a11y_enabled:
                    self.a11y_enabled = new
                    flags_changed = True
                    if new:
                        self._asked_a11y = False
            if self.active is BackendKind.NONROOT and not self.projection_authorized:
                self._projection_lost(actions)
                changed = True
                if self.in_session:
                    close_reason = "backend_lost"
            elif self.active is BackendKind.ROOT:
                # Root backend capabilities do not depend on these flags.
                changed = False
            else:
                resolved = self._resolve(actions)
                changed = flags_changed or resolved

        elif event == "MODE_SET":
            force_emit = True
            raw = payload.get("mode")
            try:
                mode = raw if isinstance(raw, Mode) else Mode(str(raw))
            except ValueError:
                error = ERROR_INVALID
                mode = None
            if mode is not None:
                remote = bool(payload.get("remote", False))
                if remote and not self.remote_switch_allowed:
                    error = ERROR_FORBIDDEN
                elif mode is self.requested:
                    # no-op, still answers with one mode.state
                    pass
                else:
                    self.requested = mode
                    self._root_runtime_failed = False
                    self.root_fail_count = 0
                    self._asked_consent = False
                    self._asked_a11y = False
                    if mode is Mode.NONROOT:
                        changed = self._resolve(actions)
                    elif self.active is BackendKind.ROOT and self.root_available:
                        # Stay on root; just stop preferring/avoiding it.
                        self.fallback_reason = None
                        changed = True
                    else:
                        # Re-probe root; tear down whatever is active first.
                        if self.active is not BackendKind.NONE:
                            self._activate(BackendKind.NONE, actions)
                        self.root_available = None
                        self.root_probe_reason = None
                        self.fallback_reason = None
                        changed = True
                        self._resolve(actions)

        elif event == "START_SESSION":
            self.in_session = True
            if self.active is BackendKind.NONE:
                changed = self._resolve(actions)

        elif event == "SESSION_ENDED":
            self.in_session = False

        else:
            raise ValueError(f"unknown event {event!r}")

        if (changed and self.in_session) or force_emit:
            _add(actions, EMIT_MODE_STATE)
        if close_reason is not None:
            self.in_session = False
            _add(actions, SESSION_CLOSE)

        return Outcome(
            requested=self.requested,
            active=self.active,
            root_available=self.root_available,
            fallback_reason=self.fallback_reason,
            root_fail_count=self.root_fail_count,
            in_session=self.in_session,
            actions=tuple(actions),
            error=error,
            session_close_reason=close_reason,
        )
