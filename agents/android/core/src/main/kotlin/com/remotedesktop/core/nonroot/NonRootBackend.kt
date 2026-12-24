package com.remotedesktop.core.nonroot

import com.remotedesktop.core.backend.BackendProbe
import com.remotedesktop.core.backend.CaptureBackend
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.backend.EncodedFrame
import com.remotedesktop.core.backend.HostBackend
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.backend.NonRootCapabilities
import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.BackendError
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.StreamSpec

/**
 * The AccessibilityService side of the non-root backend (ARCHITECTURE §5.3).
 *
 * Pure interface in core so the phone/TV modules (and JVM tests) can supply their own
 * implementation. The Android implementation lives in `RdAccessibilityService`.
 */
interface AccessibilityBridge {
    /** True when the user has enabled this app's AccessibilityService. */
    fun isEnabled(): Boolean

    /** Keys/pointer/text this service can actually execute at the given API level. */
    fun capabilities(platform: HostPlatform, apiLevel: Int): InputCapabilities

    /** Throws [ActionError] (UNSUPPORTED_ACTION / ACTION_FAILED). */
    fun dispatch(action: InputAction)
}

/**
 * Non-root host backend (ARCHITECTURE §5.3):
 *  - capture: MediaProjection (foreground service, per-session consent on Android 14+);
 *    readiness = projection authorized;
 *  - input: AccessibilityService dispatchGesture / ACTION_SET_TEXT / global actions / node click;
 *    a11y disabled → capture-only (`input` = none).
 *
 * Rule R9: AccessibilityService availability never gates non-root readiness; it only
 * determines input capabilities.
 */
class NonRootBackend(
    private val platform: HostPlatform,
    private val apiLevel: Int,
    private val capture: CaptureBackend,
    private val a11y: AccessibilityBridge,
) : HostBackend {

    override val kind: BackendKind = BackendKind.NONROOT

    @Volatile private var spec: StreamSpec = Preset.BALANCED.spec

    override val captureCapabilities: CaptureCapabilities get() = capture.capabilities()

    override val inputCapabilities: InputCapabilities
        get() = if (a11y.isEnabled()) a11y.capabilities(platform, apiLevel) else InputCapabilities.NONE

    override fun probe(): BackendProbe =
        if (capture.isReady()) BackendProbe(true, null)
        else BackendProbe(false, FallbackReason.NONROOT_PERMISSION_MISSING)

    override fun start(spec: StreamSpec) {
        this.spec = spec
        capture.start(spec)
    }

    override fun stop() {
        capture.stop()
    }

    override fun configure(spec: StreamSpec) {
        this.spec = spec
        capture.configure(spec)
    }

    override fun captureFrame(): EncodedFrame = capture.captureFrame()

    override fun reencode(frame: EncodedFrame, quality: Int): EncodedFrame? = capture.reencode(frame, quality)

    override fun dispatch(action: InputAction) {
        if (!a11y.isEnabled()) {
            throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "accessibility service is not enabled")
        }
        // Capability gate: never claim a key/text/pointer the service cannot inject.
        val caps = inputCapabilities
        when (action) {
            is InputAction.PointerMove, is InputAction.PointerDown, is InputAction.PointerUp ->
                throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "non-root backend does not support hover or button down/up")
            is InputAction.Key -> {
                if (action.code !in caps.keys) {
                    throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "key ${action.code} is not injectable on API $apiLevel ($platform)")
                }
            }
            is InputAction.Text -> {
                if (caps.text == com.remotedesktop.core.protocol.TextInjection.NONE) {
                    throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "text injection is not available")
                }
            }
            else -> {
                val kind = when (action) {
                    is InputAction.PointerClick -> "click"
                    is InputAction.PointerScroll -> "scroll"
                    is InputAction.PointerDrag -> "drag"
                    else -> "click"
                }
                if (kind !in caps.pointer) {
                    throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "pointer action '$kind' is not available")
                }
            }
        }
        a11y.dispatch(action)
    }
}

/** True when a [BackendError] should trigger the non-root permission fallback. */
fun BackendError.isPermissionLoss(): Boolean = fallbackReason == FallbackReason.NONROOT_PERMISSION_MISSING.wire
