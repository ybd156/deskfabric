package com.remotedesktop.core.protocol

/** Wire error codes (PROTOCOL.md §10.2, frozen). */
enum class ErrorCode(
    val wire: String,
    val httpStatus: Int?,
    val wsClose: Int?,
    val retryable: Boolean,
) {
    INVALID_REQUEST("INVALID_REQUEST", 400, null, false),
    UNSUPPORTED_TYPE("UNSUPPORTED_TYPE", null, null, false),
    UNSUPPORTED_VERSION("UNSUPPORTED_VERSION", 400, 4005, false),
    AUTH_REQUIRED("AUTH_REQUIRED", 401, 4001, false),
    AUTH_FAILED("AUTH_FAILED", 401, 4002, false),
    FORBIDDEN("FORBIDDEN", 403, 4006, false),
    NOT_FOUND("NOT_FOUND", 404, null, false),
    HOST_OFFLINE("HOST_OFFLINE", 409, 4008, true),
    SESSION_BUSY("SESSION_BUSY", 409, 4007, true),
    SESSION_NOT_FOUND("SESSION_NOT_FOUND", 404, 4013, false),
    PAYLOAD_TOO_LARGE("PAYLOAD_TOO_LARGE", 413, 4010, false),
    FRAME_TOO_LARGE("FRAME_TOO_LARGE", 413, 4009, false),
    INVALID_FRAME("INVALID_FRAME", null, null, true),
    INVALID_ACTION("INVALID_ACTION", 400, null, false),
    UNSUPPORTED_ACTION("UNSUPPORTED_ACTION", null, null, false),
    ACTION_FAILED("ACTION_FAILED", null, null, true),
    PAIR_CODE_INVALID("PAIR_CODE_INVALID", 400, null, false),
    PAIR_CODE_EXPIRED("PAIR_CODE_EXPIRED", 410, null, false),
    PAIR_CODE_USED("PAIR_CODE_USED", 409, null, false),
    PAIR_ATTEMPTS_EXCEEDED("PAIR_ATTEMPTS_EXCEEDED", 429, null, false),
    RATE_LIMITED("RATE_LIMITED", 429, 4004, true),
    DEVICE_REPLACED("DEVICE_REPLACED", null, 4011, false),
    HEARTBEAT_TIMEOUT("HEARTBEAT_TIMEOUT", null, 4012, true),
    SHUTDOWN("SHUTDOWN", null, 4014, true),
    INTERNAL("INTERNAL", 500, 1011, true);

    companion object {
        private val byWire = values().associateBy { it.wire }
        fun fromWire(wire: String): ErrorCode? = byWire[wire]
    }
}

/** WebSocket close codes (PROTOCOL.md §10.1). */
object CloseCode {
    const val NORMAL = 1000
    const val MESSAGE_TOO_BIG = 1009
    const val INTERNAL_ERROR = 1011
    const val AUTH_REQUIRED = 4001
    const val AUTH_FAILED = 4002
    const val PROTOCOL_ERROR = 4003
    const val RATE_LIMITED = 4004
    const val UNSUPPORTED_VERSION = 4005
    const val FORBIDDEN = 4006
    const val SESSION_BUSY = 4007
    const val HOST_OFFLINE = 4008
    const val FRAME_TOO_LARGE = 4009
    const val PAYLOAD_TOO_LARGE = 4010
    const val DEVICE_REPLACED = 4011
    const val HEARTBEAT_TIMEOUT = 4012
    const val SESSION_NOT_FOUND = 4013
    const val SHUTDOWN = 4014
}

/** Typed protocol error carried by [ProtocolException]. */
class ProtocolException(
    val code: ErrorCode,
    message: String,
    val ref: String? = null,
) : Exception(message)

/** Error raised by a capture backend. [fallbackReason] is set when it should trigger the §5.5 fallback. */
class BackendError(
    val code: String,
    message: String,
    val fallbackReason: String? = null,
) : Exception(message)

/** Error raised when an input action cannot be executed by a backend (maps to a wire code). */
class ActionError(
    val code: ErrorCode,
    message: String,
) : Exception(message)
