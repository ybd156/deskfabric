package com.remotedesktop.core.backend

import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.BackendError
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.StreamSpec

/** One encoded frame ready for the relay (JPEG, long edge ≤ stream long_edge). */
data class EncodedFrame(
    val width: Int,
    val height: Int,
    val jpeg: ByteArray,
    val tsMs: Long = System.currentTimeMillis(),
) {
    // ByteArray in a data class: use content equality for tests.
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is EncodedFrame) return false
        return width == other.width && height == other.height && jpeg.contentEquals(other.jpeg)
    }

    override fun hashCode(): Int = 31 * (31 * width + height) + jpeg.contentHashCode()
}

/** Result of root detection (`su -c id`, 5 s timeout). */
data class BackendProbe(
    val available: Boolean,
    val reason: FallbackReason? = null,
)

/** Static policy for one host instance (ARCHITECTURE §5.5). */
data class BackendPolicy(
    val remoteSwitchAllowed: Boolean = true,
    /** The root-detection command used by [HostBackend.probe]. */
    val probeTimeoutMs: Long = 5_000L,
)

/** Capture backend (ARCHITECTURE §5.1). Implementations throw [BackendError]. */
interface CaptureBackend {
    val kind: String

    /** True when the capture backend is authorized and able to produce frames right now. */
    fun isReady(): Boolean

    /** Idempotent; throws [BackendError] with a [FallbackReason] when capture cannot start. */
    fun start(spec: StreamSpec)

    /** Apply a new stream spec without restarting capture (cheap, optional). */
    fun configure(spec: StreamSpec) {}

    fun stop()

    /** One frame; throws [BackendError] when the frame could not be produced. */
    fun captureFrame(): EncodedFrame

    /**
     * Re-encode an already captured frame at a lower JPEG [quality] (bitrate budget).
     * Returns null when the backend cannot re-encode or the encode failed.
     */
    fun reencode(frame: EncodedFrame, quality: Int): EncodedFrame? = null

    fun capabilities(): CaptureCapabilities
}

/** Input backend (ARCHITECTURE §5.1). Implementations throw [ActionError]. */
interface InputBackend {
    fun dispatch(action: InputAction)

    fun capabilities(): InputCapabilities
}

/** A complete host backend (root or non-root). */
interface HostBackend {
    val kind: BackendKind

    /** Cheap, side-effect free readiness probe. */
    fun probe(): BackendProbe

    fun start(spec: StreamSpec)

    fun stop()

    fun configure(spec: StreamSpec)

    fun captureFrame(): EncodedFrame

    /** Re-encode an already captured frame at a lower JPEG [quality]; null when unsupported. */
    fun reencode(frame: EncodedFrame, quality: Int): EncodedFrame? = null

    fun dispatch(action: InputAction)

    val captureCapabilities: CaptureCapabilities
    val inputCapabilities: InputCapabilities
}

/** Converts a raw PNG screenshot to a JPEG frame within the stream bounds. */
interface FrameEncoder {
    fun transcodePng(png: ByteArray, maxLongEdge: Int, quality: Int): EncodedFrame
}

/** Root capability table (ARCHITECTURE §5.4 / PROTOCOL §6.2; matches the t3 reference model). */
object RootCapabilities {
    /** Root `screencap` capture is slow (one PNG per command), so it stays at 15 fps. */
    const val ROOT_MAX_FPS = 15
    const val MAX_FPS = ROOT_MAX_FPS
    const val MAX_LONG_EDGE = 1280

    val POINTER: List<String> = listOf("click", "scroll", "drag")

    /** 32 keys: the t3 model's root key list (Insert/End executable but not declared). */
    val KEYS: List<String> = listOf(
        "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter",
        "Back", "Home", "Menu", "Enter", "Escape",
        "Tab", "Space", "Backspace", "Delete", "PageUp", "PageDown",
        "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight",
        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    )

    val CAPTURE: CaptureCapabilities =
        CaptureCapabilities(com.remotedesktop.core.protocol.CaptureBackendKind.ROOT_SCREENCAP, MAX_FPS, MAX_LONG_EDGE, true)

    val INPUT: InputCapabilities =
        InputCapabilities(POINTER, KEYS, com.remotedesktop.core.protocol.KeyInjection.ROOT_INPUT, com.remotedesktop.core.protocol.TextInjection.ROOT_INPUT)
}

/**
 * Non-root capability table, API-level aware (ARCHITECTURE §5.4, PROTOCOL §6.2 errata).
 *
 * - API 31+: D-pad keys via `GLOBAL_ACTION_DPAD_*` (+ `Enter` via `GLOBAL_ACTION_DPAD_CENTER`).
 * - API 28–30: `Dpad*` MUST NOT be declared (no global D-pad action); `Enter` via node-click heuristic.
 * - `Menu` is never declared (no injection channel).
 * - `Escape` maps to `GLOBAL_ACTION_BACK` on phones (not declared on TV, where it is not in the TV key set).
 * - No AccessibilityService → no input at all (`input` = none), capture stays MediaProjection.
 */
object NonRootCapabilities {
    /** MediaProjection capture can sustain 60 fps (protocol v1.5). */
    const val NONROOT_MAX_FPS = 60
    const val MAX_FPS = NONROOT_MAX_FPS
    const val MAX_LONG_EDGE = 1280
    const val MIN_API_FOR_DPAD = 31
    const val MIN_API_LEVEL = 28

    val POINTER: List<String> = listOf("click", "scroll", "drag")

    val CAPTURE: CaptureCapabilities =
        CaptureCapabilities(com.remotedesktop.core.protocol.CaptureBackendKind.MEDIA_PROJECTION, MAX_FPS, MAX_LONG_EDGE, true)

    /** Keys executable by the non-root backend at [apiLevel] for [platform]. */
    fun keys(platform: HostPlatform, apiLevel: Int): List<String> {
        val tv = platform == HostPlatform.ANDROID_TV
        return if (apiLevel >= MIN_API_FOR_DPAD) {
            if (tv) {
                // ARCH §5.4 1a: exactly these 8 keys on Android TV.
                listOf("DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Enter", "Back", "Home")
            } else {
                listOf("DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Enter", "Back", "Home", "Escape")
            }
        } else {
            if (tv) {
                // ARCH §5.4 1b: API 28–30 TV must not declare Dpad*.
                listOf("DpadCenter", "Enter", "Back", "Home")
            } else {
                listOf("DpadCenter", "Enter", "Back", "Home", "Escape")
            }
        }
    }

    fun input(platform: HostPlatform, apiLevel: Int, a11yEnabled: Boolean): InputCapabilities {
        if (!a11yEnabled) return InputCapabilities.NONE
        return InputCapabilities(
            pointer = POINTER,
            keys = keys(platform, apiLevel),
            keyInjection = com.remotedesktop.core.protocol.KeyInjection.ACCESSIBILITY_NODES,
            text = com.remotedesktop.core.protocol.TextInjection.ACCESSIBILITY,
        )
    }
}

/** Convenience: unsupported action error for the current backend. */
fun unsupported(action: String, detail: String = "not supported by the active backend"): ActionError =
    ActionError(ErrorCode.UNSUPPORTED_ACTION, "$action: $detail")
