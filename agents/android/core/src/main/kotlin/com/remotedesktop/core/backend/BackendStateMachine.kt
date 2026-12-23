package com.remotedesktop.core.backend

import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.Mode

/** Actions returned to the host shell, which actually performs them. */
enum class HostAction {
    /** `su -c id`, 5 s timeout. */
    PROBE_ROOT,
    /** screencap -p loop. */
    START_ROOT_CAPTURE,
    STOP_ROOT_CAPTURE,
    /** MediaProjection consent dialog. */
    REQUEST_CAPTURE_CONSENT,
    /** startForeground + getMediaProjection. */
    START_MEDIA_PROJECTION,
    RELEASE_MEDIA_PROJECTION,
    PROMPT_ENABLE_ACCESSIBILITY,
    /** mode.state + capabilities. */
    EMIT_MODE_STATE,
    /** session.close{reason:"backend_lost"}. */
    SESSION_CLOSE,
}

/** Events accepted by [BackendStateMachine.handle]. */
sealed class BackendEvent {
    object Startup : BackendEvent()
    object Resolve : BackendEvent()
    data class RootProbeResult(val ok: Boolean, val reason: FallbackReason? = null) : BackendEvent()
    object RootCmdOk : BackendEvent()
    object RootCmdFailed : BackendEvent()
    object RootLost : BackendEvent()
    object ProjectionGranted : BackendEvent()
    object ProjectionDenied : BackendEvent()
    object ProjectionStopped : BackendEvent()
    data class PermissionChanged(val projectionAuthorized: Boolean? = null, val a11yEnabled: Boolean? = null) : BackendEvent()
    data class ModeSet(val mode: String, val remote: Boolean = false) : BackendEvent()
    object StartSession : BackendEvent()
    object SessionEnded : BackendEvent()
}

/** Result of one state-machine step. */
data class Outcome(
    val requested: Mode,
    val active: BackendKind,
    val rootAvailable: Boolean?,
    val fallbackReason: FallbackReason?,
    val rootFailCount: Int,
    val inSession: Boolean,
    val actions: List<HostAction>,
    val error: ErrorCode? = null,
    val sessionCloseReason: String? = null,
)

/**
 * Executable Kotlin implementation of the frozen BackendManager state machine
 * (ARCHITECTURE §5.5, PROTOCOL §11.3). The historical spike reference model
 * was removed per the no-Python policy; this implementation and its unit
 * tests are authoritative.
 *
 * Single-threaded, I/O-free: call [handle] and execute the returned
 * [Outcome.actions]. All rules (1–6) and the R9 ruling (non-root readiness =
 * MediaProjection authorized; Accessibility only affects input capabilities)
 * are covered by the Kotlin unit tests.
 */
class BackendStateMachine(
    requested: Mode = Mode.AUTO,
    remoteSwitchAllowed: Boolean = true,
    a11yEnabled: Boolean = false,
    projectionAuthorized: Boolean = false,
) {
    var requested: Mode = requested
        private set
    var active: BackendKind = BackendKind.NONE
        private set
    /** null = not probed yet. */
    var rootAvailable: Boolean? = null
        private set
    var rootProbeReason: FallbackReason? = null
        private set
    var projectionAuthorized: Boolean = projectionAuthorized
        private set
    var a11yEnabled: Boolean = a11yEnabled
        private set
    var remoteSwitchAllowed: Boolean = remoteSwitchAllowed
        private set
    var fallbackReason: FallbackReason? = null
        private set
    var rootFailCount: Int = 0
        private set
    var inSession: Boolean = false
        private set

    private var rootRuntimeFailed = false
    private var probePending = false
    private var askedConsent = false
    private var askedA11y = false

    val nonrootReady: Boolean get() = projectionAuthorized

    /** Timestamp (ms) of the last requested/active change, for `mode.state.since`. */
    var since: Long = 0L
        private set

    private fun add(actions: MutableList<HostAction>, action: HostAction) {
        if (action !in actions) actions.add(action)
    }

    private fun activate(new: BackendKind, actions: MutableList<HostAction>): Boolean {
        val old = active
        if (old == new) return false
        if (old == BackendKind.ROOT && new != BackendKind.ROOT) {
            add(actions, HostAction.STOP_ROOT_CAPTURE)
            rootFailCount = 0
        }
        if (old == BackendKind.NONROOT && new != BackendKind.NONROOT) {
            add(actions, HostAction.RELEASE_MEDIA_PROJECTION)
            projectionAuthorized = false
            askedConsent = false
        }
        active = new
        if (new == BackendKind.ROOT) {
            add(actions, HostAction.START_ROOT_CAPTURE)
        } else if (new == BackendKind.NONROOT) {
            add(actions, HostAction.START_MEDIA_PROJECTION)
        }
        return true
    }

    private fun requestProbe(actions: MutableList<HostAction>) {
        if (!probePending) {
            probePending = true
            add(actions, HostAction.PROBE_ROOT)
        }
    }

    private fun rootReason(): FallbackReason {
        if (rootRuntimeFailed) return FallbackReason.ROOT_COMMAND_FAILED
        return rootProbeReason ?: FallbackReason.ROOT_NOT_GRANTED
    }

    private fun toNonroot(
        actions: MutableList<HostAction>,
        rootReason: FallbackReason?,
        noneReason: FallbackReason?,
    ): Boolean {
        if (nonrootReady) {
            var changed = activate(BackendKind.NONROOT, actions)
            if (fallbackReason != rootReason) {
                fallbackReason = rootReason
                changed = true
            }
            askedConsent = false
            if (!a11yEnabled && !askedA11y) {
                add(actions, HostAction.PROMPT_ENABLE_ACCESSIBILITY)
                askedA11y = true
            }
            return changed
        }
        var changed = activate(BackendKind.NONE, actions)
        val target = rootReason ?: noneReason
        if (fallbackReason != target) {
            fallbackReason = target
            changed = true
        }
        if (!askedConsent) {
            add(actions, HostAction.REQUEST_CAPTURE_CONSENT)
            askedConsent = true
        }
        if (!a11yEnabled && !askedA11y) {
            add(actions, HostAction.PROMPT_ENABLE_ACCESSIBILITY)
            askedA11y = true
        }
        return changed
    }

    private fun resolve(actions: MutableList<HostAction>): Boolean {
        if (requested == Mode.NONROOT) {
            return toNonroot(actions, null, FallbackReason.NONROOT_PERMISSION_MISSING)
        }
        if (rootAvailable == null && !rootRuntimeFailed) {
            requestProbe(actions)
            return false
        }
        if (rootAvailable == true && !rootRuntimeFailed) {
            var changed = activate(BackendKind.ROOT, actions)
            if (fallbackReason != null) {
                fallbackReason = null
                changed = true
            }
            return changed
        }
        val reason = rootReason()
        return toNonroot(actions, reason, reason)
    }

    /** Rule 4: root failed at runtime → stop it and try non-root. */
    private fun rootRuntimeFailure(actions: MutableList<HostAction>) {
        rootRuntimeFailed = true
        rootAvailable = false
        activate(BackendKind.NONE, actions) // emits STOP_ROOT_CAPTURE
        rootFailCount = 0
        fallbackReason = FallbackReason.ROOT_COMMAND_FAILED
        askedConsent = false
        askedA11y = false
        if (nonrootReady) {
            activate(BackendKind.NONROOT, actions)
        } else {
            add(actions, HostAction.REQUEST_CAPTURE_CONSENT)
            askedConsent = true
            if (!a11yEnabled) {
                add(actions, HostAction.PROMPT_ENABLE_ACCESSIBILITY)
                askedA11y = true
            }
        }
    }

    /** Rule 5: MediaProjection revoked while NONROOT is active. */
    private fun projectionLost() {
        projectionAuthorized = false
        askedConsent = false
        active = BackendKind.NONE // already stopped upstream
        fallbackReason = FallbackReason.NONROOT_PERMISSION_MISSING
    }

    fun handle(event: BackendEvent, nowMs: Long = 0L): Outcome {
        val actions = ArrayList<HostAction>()
        var changed = false
        var forceEmit = false
        var error: ErrorCode? = null
        var closeReason: String? = null
        val before = Triple(requested, active, fallbackReason)

        when (event) {
            is BackendEvent.Startup -> {
                changed = resolve(actions)
            }
            is BackendEvent.Resolve -> {
                askedConsent = false
                askedA11y = false
                changed = resolve(actions)
            }
            is BackendEvent.RootProbeResult -> {
                if (probePending) {
                    probePending = false
                    rootAvailable = event.ok
                    rootProbeReason = if (event.ok) null else (event.reason ?: FallbackReason.ROOT_NOT_GRANTED)
                    changed = true
                    changed = resolve(actions) || changed
                }
            }
            is BackendEvent.RootCmdOk -> {
                rootFailCount = 0
            }
            is BackendEvent.RootCmdFailed -> {
                if (active == BackendKind.ROOT) {
                    rootFailCount += 1
                    if (rootFailCount >= ROOT_FAILURE_THRESHOLD) {
                        rootRuntimeFailure(actions)
                        changed = true
                    }
                }
            }
            is BackendEvent.RootLost -> {
                if (active == BackendKind.ROOT) {
                    rootRuntimeFailure(actions)
                    changed = true
                }
            }
            is BackendEvent.ProjectionGranted -> {
                projectionAuthorized = true
                askedConsent = false
                if (active != BackendKind.ROOT) {
                    changed = true
                    changed = resolve(actions) || changed
                }
            }
            is BackendEvent.ProjectionDenied -> {
                projectionAuthorized = false
                askedConsent = false
                if (active == BackendKind.NONE) {
                    if (fallbackReason != FallbackReason.NONROOT_PERMISSION_MISSING) {
                        fallbackReason = FallbackReason.NONROOT_PERMISSION_MISSING
                        changed = true
                    }
                }
            }
            is BackendEvent.ProjectionStopped -> {
                if (active == BackendKind.NONROOT) {
                    projectionLost()
                    changed = true
                    if (inSession) closeReason = "backend_lost"
                }
            }
            is BackendEvent.PermissionChanged -> {
                var flagsChanged = false
                event.projectionAuthorized?.let { new ->
                    if (new != projectionAuthorized) {
                        projectionAuthorized = new
                        flagsChanged = true
                        if (new) askedConsent = false
                    }
                }
                event.a11yEnabled?.let { new ->
                    if (new != a11yEnabled) {
                        a11yEnabled = new
                        flagsChanged = true
                        if (new) askedA11y = false
                    }
                }
                if (active == BackendKind.NONROOT && !projectionAuthorized) {
                    projectionLost()
                    changed = true
                    if (inSession) closeReason = "backend_lost"
                } else if (active == BackendKind.ROOT) {
                    // Root backend capabilities do not depend on these flags.
                    changed = false
                } else {
                    val resolved = resolve(actions)
                    changed = flagsChanged || resolved
                }
            }
            is BackendEvent.ModeSet -> {
                forceEmit = true
                val mode = Mode.fromWire(event.mode)
                if (mode == null) {
                    error = ErrorCode.INVALID_ACTION
                } else if (event.remote && !remoteSwitchAllowed) {
                    error = ErrorCode.FORBIDDEN
                } else if (mode == requested) {
                    // no-op, still answers with one mode.state
                } else {
                    requested = mode
                    rootRuntimeFailed = false
                    rootFailCount = 0
                    askedConsent = false
                    askedA11y = false
                    if (mode == Mode.NONROOT) {
                        changed = resolve(actions)
                    } else if (active == BackendKind.ROOT && rootAvailable == true) {
                        // Stay on root; just stop preferring/avoiding it.
                        fallbackReason = null
                        changed = true
                    } else {
                        // Re-probe root; tear down whatever is active first.
                        if (active != BackendKind.NONE) {
                            activate(BackendKind.NONE, actions)
                        }
                        rootAvailable = null
                        rootProbeReason = null
                        fallbackReason = null
                        changed = true
                        changed = resolve(actions) || changed
                    }
                }
            }
            is BackendEvent.StartSession -> {
                inSession = true
                if (active == BackendKind.NONE) {
                    changed = resolve(actions)
                }
            }
            is BackendEvent.SessionEnded -> {
                inSession = false
            }
        }

        if ((changed && inSession) || forceEmit) {
            add(actions, HostAction.EMIT_MODE_STATE)
        }
        if (closeReason != null) {
            inSession = false
            add(actions, HostAction.SESSION_CLOSE)
        }
        if (before != Triple(requested, active, fallbackReason)) {
            since = if (nowMs > 0) nowMs else since
        }
        return Outcome(
            requested = requested,
            active = active,
            rootAvailable = rootAvailable,
            fallbackReason = fallbackReason,
            rootFailCount = rootFailCount,
            inSession = inSession,
            actions = actions,
            error = error,
            sessionCloseReason = closeReason,
        )
    }

    companion object {
        const val ROOT_FAILURE_THRESHOLD = 3
    }
}
