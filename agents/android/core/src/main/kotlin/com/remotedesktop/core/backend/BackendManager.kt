package com.remotedesktop.core.backend

import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.BackendCapabilities
import com.remotedesktop.core.protocol.BackendError
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.Capabilities
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.TextInjection

/**
 * Facade over [BackendStateMachine] + the two [HostBackend]s (ARCHITECTURE §5.5).
 *
 * Responsibilities:
 *  - state machine transitions (`handle`) — auto/root/nonroot selection, permission
 *    fallback, runtime root failure (3 consecutive failures or `su` lost), remote/local
 *    mode switch, `mode.state` emission;
 *  - capability reporting for the *effective* backend (`capabilities()`), API-level aware;
 *  - input routing with a capability pre-check (`dispatch`) so the host never claims an
 *    action it cannot execute;
 *  - frame capture routing (`captureFrame`) and backend-error → state-machine event mapping
 *    (`onBackendError`, `onActionError`).
 *
 * The host shell executes [Outcome.actions] (probe root, start/stop capture, request
 * consent, prompt accessibility, emit mode.state, close session) and reports the results
 * back as [BackendEvent]s.
 */
class BackendManager(
    private val platform: HostPlatform = HostPlatform.ANDROID_PHONE,
    private val apiLevel: Int = 34,
    requested: Mode = Mode.AUTO,
    private val policy: BackendPolicy = BackendPolicy(),
    a11yEnabled: Boolean = false,
    projectionAuthorized: Boolean = false,
    private val rootBackend: HostBackend? = null,
    private val nonRootBackend: HostBackend? = null,
    private val clock: () -> Long = { System.currentTimeMillis() },
) {
    val machine: BackendStateMachine = BackendStateMachine(
        requested = requested,
        remoteSwitchAllowed = policy.remoteSwitchAllowed,
        a11yEnabled = a11yEnabled,
        projectionAuthorized = projectionAuthorized,
    )

    val requested: Mode get() = machine.requested
    val active: BackendKind get() = machine.active
    val rootAvailable: Boolean? get() = machine.rootAvailable
    val fallbackReason: FallbackReason? get() = machine.fallbackReason
    val rootFailCount: Int get() = machine.rootFailCount
    val inSession: Boolean get() = machine.inSession
    val remoteSwitchAllowed: Boolean get() = machine.remoteSwitchAllowed

    fun handle(event: BackendEvent): Outcome = machine.handle(event, clock())

    /** Capabilities of the effective backend; `input` is `none` while no backend is active. */
    fun capabilities(): Capabilities {
        val kind = machine.active
        val backend = BackendCapabilities(
            requested = machine.requested,
            active = kind,
            rootAvailable = machine.rootAvailable == true,
            fallbackReason = machine.fallbackReason,
            remoteSwitchAllowed = machine.remoteSwitchAllowed,
        )
        val capture: CaptureCapabilities
        val input: InputCapabilities
        when (kind) {
            BackendKind.ROOT -> {
                capture = rootBackend?.captureCapabilities ?: RootCapabilities.CAPTURE
                input = rootBackend?.inputCapabilities ?: RootCapabilities.INPUT
            }
            BackendKind.NONROOT -> {
                capture = nonRootBackend?.captureCapabilities ?: NonRootCapabilities.CAPTURE
                input = nonRootBackend?.inputCapabilities
                    ?: NonRootCapabilities.input(platform, apiLevel, machine.a11yEnabled)
            }
            BackendKind.NONE -> {
                capture = CaptureCapabilities.NONE
                input = InputCapabilities.NONE
            }
        }
        return Capabilities(backend, capture, input)
    }

    /** Wire payload for `mode.state` (PROTOCOL §11.3). */
    fun modeStatePayload(): com.remotedesktop.core.protocol.ModeStatePayload = com.remotedesktop.core.protocol.ModeStatePayload(
        requested = machine.requested,
        active = machine.active,
        rootAvailable = machine.rootAvailable == true,
        fallbackReason = machine.fallbackReason,
        remoteSwitchAllowed = machine.remoteSwitchAllowed,
        since = machine.since,
        capabilities = capabilities(),
    )

    /** The backend currently able to capture, or null when `active == none`. */
    fun activeBackend(): HostBackend? = when (machine.active) {
        BackendKind.ROOT -> rootBackend
        BackendKind.NONROOT -> nonRootBackend
        BackendKind.NONE -> null
    }

    /**
     * Validate [action] against the active backend's declared capabilities, then execute it.
     * Throws [ActionError] with UNSUPPORTED_ACTION (capability gate) or the backend's own
     * INVALID_ACTION / UNSUPPORTED_ACTION / ACTION_FAILED.
     */
    fun dispatch(action: InputAction) {
        val caps = capabilities().input
        val gate = capabilityViolation(action, caps)
        if (gate != null) throw ActionError(ErrorCode.UNSUPPORTED_ACTION, gate)
        val backend = activeBackend()
            ?: throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "no active backend")
        backend.dispatch(action)
    }

    /** Capture one frame from the active backend. Throws [BackendError] when none is active. */
    fun captureFrame(): EncodedFrame {
        val backend = activeBackend()
            ?: throw BackendError("no_backend", "no active backend", null)
        return backend.captureFrame()
    }

    /** Re-encode an already captured frame at a lower JPEG quality; null when unsupported. */
    fun reencode(frame: EncodedFrame, quality: Int): EncodedFrame? = activeBackend()?.reencode(frame, quality)

    /** Apply a new stream spec to the active backend (no-op when none is active). */
    fun configureStream(spec: com.remotedesktop.core.protocol.StreamSpec) {
        activeBackend()?.configure(spec)
    }

    /**
     * Stop the backend identified by [kind]. The shell calls this for a `STOP_ROOT_CAPTURE`
     * / `RELEASE_MEDIA_PROJECTION` action: by the time those actions are emitted the state
     * machine has already switched `active`, so [activeBackend] no longer points at the old
     * backend. Safe to call when that backend is absent.
     */
    fun stopBackend(kind: BackendKind) {
        when (kind) {
            BackendKind.ROOT -> rootBackend?.stop()
            BackendKind.NONROOT -> nonRootBackend?.stop()
            BackendKind.NONE -> {}
        }
    }

    /**
     * Map a capture/backend failure to the state-machine event that handles it:
     *  - ROOT + `root_command_failed` → [BackendEvent.RootCmdFailed] (3-strike fallback);
     *  - NONROOT + `nonroot_permission_missing` → [BackendEvent.ProjectionStopped].
     * Returns null when the error needs no transition (e.g. a dropped frame).
     */
    fun onBackendError(e: BackendError): Outcome? {
        return when {
            machine.active == BackendKind.ROOT && e.fallbackReason == FallbackReason.ROOT_COMMAND_FAILED.wire ->
                handle(BackendEvent.RootCmdFailed)
            machine.active == BackendKind.NONROOT && e.fallbackReason == FallbackReason.NONROOT_PERMISSION_MISSING.wire ->
                handle(BackendEvent.ProjectionStopped)
            else -> null
        }
    }

    /**
     * Map an input failure to a state-machine event: only `ACTION_FAILED` on the root
     * backend counts toward the 3-strike fallback; validation errors never do.
     */
    fun onActionError(e: ActionError): Outcome? =
        if (machine.active == BackendKind.ROOT && e.code == ErrorCode.ACTION_FAILED) {
            handle(BackendEvent.RootCmdFailed)
        } else {
            null
        }

    companion object {
        /** Returns a human-readable violation, or null when [action] is within [caps]. */
        fun capabilityViolation(action: InputAction, caps: InputCapabilities): String? {
            val pointerKind = when (action) {
                is InputAction.PointerMove -> "move"
                is InputAction.PointerClick -> "click"
                is InputAction.PointerDown -> "down"
                is InputAction.PointerUp -> "up"
                is InputAction.PointerScroll -> "scroll"
                is InputAction.PointerDrag -> "drag"
                else -> null
            }
            if (pointerKind != null) {
                return if (pointerKind in caps.pointer) null else "pointer '$pointerKind' is not supported by the active backend"
            }
            return when (action) {
                is InputAction.Key -> {
                    if (action.code !in caps.keys) {
                        "key '${action.code}' is not injectable by the active backend"
                    } else if (action.modifiers.isNotEmpty()) {
                        "key modifiers are not supported by the active backend"
                    } else if (action.action != com.remotedesktop.core.protocol.KeyAction.PRESS) {
                        "only key action 'press' is supported by the active backend"
                    } else {
                        null
                    }
                }
                is InputAction.Text ->
                    if (caps.text == TextInjection.NONE) "text injection is not supported by the active backend" else null
                else -> null
            }
        }
    }
}
