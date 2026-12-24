package com.remotedesktop.core.protocol

/** Frozen protocol constants (PROTOCOL.md v1 / wire v1.1). */
object Protocol {
    const val VERSION = 1
    const val WS_PATH = "/ws"
    const val REST_PREFIX = "/api/v1"

    const val MAX_CONTROL_BYTES = 65_536
    const val WS_MESSAGE_LIMIT_BYTES = 1_048_576
    const val HELLO_TIMEOUT_MS = 5_000L
    const val HEARTBEAT_INTERVAL_MS = 10_000L
    const val HEARTBEAT_TIMEOUT_MS = 30_000L
    const val INVITE_TIMEOUT_MS = 30_000L
    const val MAX_INPUT_MSG_PER_SEC = 60
    const val INPUT_BURST = 120
    const val MAX_QUEUED_FRAMES = 8
    const val MAX_QUEUED_FRAME_BYTES = 4 * 1024 * 1024
    const val PAIR_CODE_TTL_MS = 300_000L
    const val PAIR_CODE_MAX_ATTEMPTS = 5
    const val ENROLL_SECRET_HEADER = "X-Enroll-Secret"

    /** Token format: `rdt_` + 43 base64url characters. */
    val TOKEN_REGEX = Regex("^rdt_[A-Za-z0-9_-]{43}$")
    /** Relay account session token format: `rdu_` + 43 base64url characters. */
    val USER_TOKEN_REGEX = Regex("^rdu_[A-Za-z0-9_-]{43}$")
    val PAIR_CODE_REGEX = Regex("^[0-9]{6}$")
    val DEVICE_ID_REGEX = Regex("^dev_[0-9a-f]{16}$")
    val CONTROLLER_ID_REGEX = Regex("^ctl_[0-9a-f]{16}$")
}

/** Host platform reported in `hello.client.platform` and `devices/register`. */
enum class HostPlatform(val wire: String) {
    ANDROID_PHONE("android_phone"),
    ANDROID_TV("android_tv");

    companion object {
        fun fromWire(wire: String): HostPlatform? = values().firstOrNull { it.wire == wire }
    }
}

/** Message `type` strings (PROTOCOL.md §5.3). */
object MessageType {
    const val HELLO = "hello"
    const val HELLO_OK = "hello.ok"
    const val PING = "ping"
    const val PONG = "pong"
    const val ERROR = "error"
    const val SESSION_REQUEST = "session.request"
    const val SESSION_INVITE = "session.invite"
    const val SESSION_ACCEPT = "session.accept"
    const val SESSION_REJECT = "session.reject"
    const val SESSION_OPENED = "session.opened"
    const val SESSION_CLOSE = "session.close"
    const val SESSION_CLOSED = "session.closed"
    const val INPUT = "input"
    const val MODE_GET = "mode.get"
    const val MODE_SET = "mode.set"
    const val MODE_STATE = "mode.state"
    const val STREAM_CONFIGURE = "stream.configure"
    const val STREAM_STATE = "stream.state"
}
