package com.remotedesktop.core.protocol

/** Requested backend intent (wire `requested`). */
enum class Mode(val wire: String) {
    AUTO("auto"), ROOT("root"), NONROOT("nonroot");

    companion object {
        fun fromWire(w: String?): Mode? = values().firstOrNull { it.wire == w }
    }
}

/** Effective backend (wire `active`). */
enum class BackendKind(val wire: String) {
    ROOT("root"), NONROOT("nonroot"), NONE("none");

    companion object {
        fun fromWire(w: String?): BackendKind? = values().firstOrNull { it.wire == w }
    }
}

/** Fallback reasons (PROTOCOL §5.5, frozen). */
enum class FallbackReason(val wire: String) {
    ROOT_NOT_GRANTED("root_not_granted"),
    ROOT_UNSUPPORTED("root_unsupported"),
    ROOT_COMMAND_FAILED("root_command_failed"),
    NONROOT_PERMISSION_MISSING("nonroot_permission_missing"),
    POLICY_DISABLED("policy_disabled");

    companion object {
        fun fromWire(w: String?): FallbackReason? = values().firstOrNull { it.wire == w }
    }
}

/** Capture backend enum (PROTOCOL §5.5). */
object CaptureBackendKind {
    const val MEDIA_PROJECTION = "media_projection"
    const val ROOT_SCREENCAP = "root_screencap"
    const val GDI = "gdi"
    const val DXGI = "dxgi"
    const val NONE = "none"
}

/** `input.key_injection` enum (PROTOCOL §5.5). `network_adb` is reserved and never reported by MVP. */
object KeyInjection {
    const val SENDINPUT = "sendinput"
    const val ROOT_INPUT = "root_input"
    const val ACCESSIBILITY_NODES = "accessibility_nodes"
    const val NETWORK_ADB = "network_adb"
    const val NONE = "none"
}

/** `input.text` enum (PROTOCOL §5.5). */
object TextInjection {
    const val SENDINPUT = "sendinput"
    const val ROOT_INPUT = "root_input"
    const val ACCESSIBILITY = "accessibility"
    const val NONE = "none"
}

data class BackendCapabilities(
    val requested: Mode,
    val active: BackendKind,
    val rootAvailable: Boolean,
    val fallbackReason: FallbackReason?,
    val remoteSwitchAllowed: Boolean,
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "requested" to Json.str(requested.wire),
        "active" to Json.str(active.wire),
        "root_available" to Json.bool(rootAvailable),
        "fallback_reason" to (fallbackReason?.let { Json.str(it.wire) } ?: Json.NULL),
        "remote_switch_allowed" to Json.bool(remoteSwitchAllowed),
    )
}

data class CaptureCapabilities(
    val backend: String,
    val maxFps: Int,
    val maxLongEdge: Int,
    val secureContentBlack: Boolean,
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "backend" to Json.str(backend),
        "max_fps" to Json.num(maxFps),
        "max_long_edge" to Json.num(maxLongEdge),
        "secure_content_black" to Json.bool(secureContentBlack),
    )

    companion object {
        val NONE = CaptureCapabilities(CaptureBackendKind.NONE, 0, 0, false)
    }
}

data class InputCapabilities(
    val pointer: List<String>,
    val keys: List<String>,
    val keyInjection: String,
    val text: String,
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "pointer" to Json.arr(pointer.map { Json.str(it) }),
        "keys" to Json.arr(keys.map { Json.str(it) }),
        "key_injection" to Json.str(keyInjection),
        "text" to Json.str(text),
    )

    companion object {
        val NONE = InputCapabilities(emptyList(), emptyList(), KeyInjection.NONE, TextInjection.NONE)
    }
}

/** PROTOCOL §5.5 `capabilities` object (frozen). */
data class Capabilities(
    val backend: BackendCapabilities,
    val capture: CaptureCapabilities,
    val input: InputCapabilities,
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "backend" to backend.toJson(),
        "capture" to capture.toJson(),
        "input" to input.toJson(),
    )

    /** True when the host has any usable capture backend (session.accept precondition). */
    val hasCaptureBackend: Boolean
        get() = backend.active != BackendKind.NONE && capture.backend != CaptureBackendKind.NONE

    companion object {
        fun fromJson(v: JsonValue.Obj): Capabilities {
            val b = v.obj("backend") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "capabilities.backend missing")
            val c = v.obj("capture") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "capabilities.capture missing")
            val i = v.obj("input") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "capabilities.input missing")
            return Capabilities(
                backend = BackendCapabilities(
                    requested = Mode.fromWire(b.string("requested")) ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad backend.requested"),
                    active = BackendKind.fromWire(b.string("active")) ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad backend.active"),
                    rootAvailable = b.bool("root_available") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad backend.root_available"),
                    fallbackReason = b.stringOrNull("fallback_reason")?.let {
                        FallbackReason.fromWire(it) ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad backend.fallback_reason")
                    },
                    remoteSwitchAllowed = b.bool("remote_switch_allowed") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad backend.remote_switch_allowed"),
                ),
                capture = CaptureCapabilities(
                    backend = c.string("backend") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad capture.backend"),
                    maxFps = c.int("max_fps") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad capture.max_fps"),
                    maxLongEdge = c.int("max_long_edge") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad capture.max_long_edge"),
                    secureContentBlack = c.bool("secure_content_black") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad capture.secure_content_black"),
                ),
                input = InputCapabilities(
                    pointer = i.stringList("pointer") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad input.pointer"),
                    keys = i.stringList("keys") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad input.keys"),
                    keyInjection = i.string("key_injection") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad input.key_injection"),
                    text = i.string("text") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "bad input.text"),
                ),
            )
        }
    }
}
