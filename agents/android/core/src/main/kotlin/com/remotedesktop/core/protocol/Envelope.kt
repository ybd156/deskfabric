package com.remotedesktop.core.protocol

/**
 * Message envelope (PROTOCOL §5.2):
 * `{type, id?, session_id?, ts?, payload}`. All JSON text frames use it.
 */
data class Envelope(
    val type: String,
    val id: String? = null,
    val sessionId: String? = null,
    val ts: Long? = null,
    val payload: JsonValue.Obj = EMPTY,
) {
    fun toJson(): JsonValue.Obj {
        val m = LinkedHashMap<String, JsonValue>()
        m["type"] = Json.str(type)
        id?.let { m["id"] = Json.str(it) }
        sessionId?.let { m["session_id"] = Json.str(it) }
        ts?.let { m["ts"] = Json.num(it) }
        m["payload"] = payload
        return JsonValue.Obj(m)
    }

    fun encode(): String = JsonWriter.write(toJson())

    companion object {
        val EMPTY = JsonValue.Obj(emptyMap())

        /**
         * Parse and structurally validate an inbound text frame. Enforces the
         * 64 KiB control-message limit and the envelope rules of §5.2.
         */
        fun parse(text: String): Envelope {
            if (text.toByteArray(Charsets.UTF_8).size > Protocol.MAX_CONTROL_BYTES) {
                throw ProtocolException(ErrorCode.PAYLOAD_TOO_LARGE, "control message exceeds ${Protocol.MAX_CONTROL_BYTES} bytes")
            }
            val root = try {
                JsonParser.parse(text)
            } catch (e: JsonException) {
                throw ProtocolException(ErrorCode.INVALID_REQUEST, "invalid JSON: ${e.message}")
            }
            val o = root as? JsonValue.Obj ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "envelope must be a JSON object")
            val type = o.string("type") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "envelope.type missing or not a string")
            if (type.isEmpty()) throw ProtocolException(ErrorCode.INVALID_REQUEST, "envelope.type is empty")
            val id = o.stringOrNull("id")?.also {
                if (it.isEmpty() || it.length > 32) throw ProtocolException(ErrorCode.INVALID_REQUEST, "envelope.id must be 1..32 chars")
            }
            val sessionId = o.stringOrNull("session_id")?.also {
                if (it.isEmpty()) throw ProtocolException(ErrorCode.INVALID_REQUEST, "envelope.session_id is empty")
            }
            val ts = if (o.has("ts") && !o.isNull("ts")) {
                o.long("ts") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "envelope.ts must be an integer")
            } else {
                null
            }
            val payload: JsonValue.Obj = when {
                !o.has("payload") || o.isNull("payload") -> EMPTY
                else -> o.obj("payload") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "envelope.payload must be an object")
            }
            return Envelope(type, id, sessionId, ts, payload)
        }
    }
}

/** `hello.ok` payload (PROTOCOL §5.1). */
data class HelloOk(
    val proto: Int,
    val role: String,
    val deviceId: String?,
    val controllerId: String?,
    val serverTime: Long,
    val limits: Limits,
) {
    data class Limits(
        val helloTimeoutMs: Long,
        val heartbeatIntervalMs: Long,
        val heartbeatTimeoutMs: Long,
        val inviteTimeoutMs: Long,
        val maxControlBytes: Long,
        val maxFrameBytes: Long,
        val maxInputMsgPerSec: Long,
        /** Relay-side fps cap (protocol v1.5); defaults to the protocol hard limit. */
        val maxStreamFps: Int = StreamSpec.FPS_MAX,
    )

    companion object {
        fun fromPayload(p: JsonValue.Obj): HelloOk {
            fun req(key: String): JsonValue = p[key] ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "hello.ok missing '$key'")
            val proto = p.int("proto") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "hello.ok.proto missing")
            if (proto != Protocol.VERSION) throw ProtocolException(ErrorCode.UNSUPPORTED_VERSION, "unsupported proto $proto")
            val role = p.string("role") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "hello.ok.role missing")
            val lim = p.obj("limits") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "hello.ok.limits missing")
            fun limLong(k: String): Long = lim.long(k) ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "hello.ok.limits.$k missing")
            return HelloOk(
                proto = proto,
                role = role,
                deviceId = p.stringOrNull("device_id"),
                controllerId = p.stringOrNull("controller_id"),
                serverTime = p.long("server_time") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "hello.ok.server_time missing"),
                limits = Limits(
                    helloTimeoutMs = limLong("hello_timeout_ms"),
                    heartbeatIntervalMs = limLong("heartbeat_interval_ms"),
                    heartbeatTimeoutMs = limLong("heartbeat_timeout_ms"),
                    inviteTimeoutMs = limLong("invite_timeout_ms"),
                    maxControlBytes = limLong("max_control_bytes"),
                    maxFrameBytes = limLong("max_frame_bytes"),
                    maxInputMsgPerSec = limLong("max_input_msg_per_sec"),
                    maxStreamFps = lim.int("max_stream_fps") ?: StreamSpec.FPS_MAX,
                ),
            )
        }
    }
}

/** `session.invite` (R→H). */
data class SessionInvite(
    val sessionId: String,
    val controllerId: String,
    val controllerName: String,
    val controllerPlatform: String,
    val requestedPreset: String,
) {
    companion object {
        fun fromEnvelope(env: Envelope): SessionInvite {
            if (env.type != MessageType.SESSION_INVITE) throw ProtocolException(ErrorCode.INVALID_REQUEST, "not a session.invite")
            val sid = env.sessionId ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "session.invite requires session_id")
            val p = env.payload
            val ctl = p.obj("controller") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "session.invite.controller missing")
            val requested = p.obj("requested")
            val preset = requested?.stringOrNull("preset") ?: "balanced"
            if (Preset.fromWire(preset) == null) throw ProtocolException(ErrorCode.INVALID_REQUEST, "unknown requested preset: $preset")
            return SessionInvite(
                sessionId = sid,
                controllerId = ctl.string("controller_id") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "controller.controller_id missing"),
                controllerName = ctl.string("name") ?: "",
                controllerPlatform = ctl.string("platform") ?: "",
                requestedPreset = preset,
            )
        }
    }
}

/** `session.opened` (R→H). */
data class SessionOpened(
    val sessionId: String,
    val hostName: String,
    val hostPlatform: String,
    val controllerName: String,
    val controllerPlatform: String,
    val capabilities: Capabilities?,
    val stream: StreamSpec?,
) {
    companion object {
        fun fromEnvelope(env: Envelope): SessionOpened {
            if (env.type != MessageType.SESSION_OPENED) throw ProtocolException(ErrorCode.INVALID_REQUEST, "not a session.opened")
            val sid = env.sessionId ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "session.opened requires session_id")
            val p = env.payload
            val host = p.obj("host")
            val ctl = p.obj("controller")
            val caps = p.obj("capabilities")?.let { Capabilities.fromJson(it) }
            val stream = p.obj("stream")?.let { s ->
                StreamSpec(
                    preset = s.string("preset") ?: "custom",
                    longEdge = s.int("long_edge") ?: 0,
                    fps = s.int("fps") ?: 0,
                    quality = s.int("quality") ?: 0,
                    maxBitrateKbps = s.int("max_bitrate_kbps") ?: 0,
                )
            }
            return SessionOpened(
                sessionId = sid,
                hostName = host?.string("name") ?: "",
                hostPlatform = host?.string("platform") ?: "",
                controllerName = ctl?.string("name") ?: "",
                controllerPlatform = ctl?.string("platform") ?: "",
                capabilities = caps,
                stream = stream,
            )
        }
    }
}

/** `session.closed` (R→H). */
data class SessionClosed(val sessionId: String, val reason: String, val detail: String?) {
    companion object {
        fun fromEnvelope(env: Envelope): SessionClosed {
            if (env.type != MessageType.SESSION_CLOSED) throw ProtocolException(ErrorCode.INVALID_REQUEST, "not a session.closed")
            val sid = env.sessionId ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "session.closed requires session_id")
            val reason = env.payload.string("reason") ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "session.closed.reason missing")
            return SessionClosed(sid, reason, env.payload.stringOrNull("detail"))
        }
    }
}

/** Error frame payload (`error.payload`, PROTOCOL §2.4). */
data class ErrorPayload(val code: String, val message: String, val retryable: Boolean, val ref: String?) {
    companion object {
        fun fromPayload(p: JsonValue.Obj): ErrorPayload = ErrorPayload(
            code = p.string("code") ?: "INTERNAL",
            message = p.string("message") ?: "",
            retryable = p.bool("retryable") ?: false,
            ref = p.stringOrNull("ref"),
        )
    }
}

/** `mode.state` payload (PROTOCOL §11.3). */
data class ModeStatePayload(
    val requested: Mode,
    val active: BackendKind,
    val rootAvailable: Boolean,
    val fallbackReason: FallbackReason?,
    val remoteSwitchAllowed: Boolean,
    val since: Long,
    val capabilities: Capabilities,
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "requested" to Json.str(requested.wire),
        "active" to Json.str(active.wire),
        "root_available" to Json.bool(rootAvailable),
        "fallback_reason" to (fallbackReason?.let { Json.str(it.wire) } ?: Json.NULL),
        "remote_switch_allowed" to Json.bool(remoteSwitchAllowed),
        "since" to Json.num(since),
        "capabilities" to capabilities.toJson(),
    )
}

/** Outbound message builders. */
object Messages {
    fun helloHost(
        deviceId: String,
        token: String,
        clientName: String,
        platform: HostPlatform,
        version: String? = null,
        id: String? = "h-1",
    ): Envelope {
        val client = LinkedHashMap<String, JsonValue>()
        client["name"] = Json.str(clientName)
        client["platform"] = Json.str(platform.wire)
        version?.let { client["version"] = Json.str(it) }
        return Envelope(
            type = MessageType.HELLO,
            id = id,
            payload = Json.obj(
                "proto" to Json.num(Protocol.VERSION),
                "role" to Json.str("host"),
                "device_id" to Json.str(deviceId),
                "token" to Json.str(token),
                "client" to JsonValue.Obj(client),
            ),
        )
    }

    fun ping(echo: Long, id: String? = null): Envelope =
        Envelope(MessageType.PING, id = id, payload = Json.obj("echo" to Json.num(echo)))

    fun error(code: ErrorCode, message: String, ref: String? = null, id: String? = null): Envelope =
        Envelope(
            type = MessageType.ERROR,
            id = id,
            payload = Json.obj(
                "code" to Json.str(code.wire),
                "message" to Json.str(message.take(512)),
                "retryable" to Json.bool(code.retryable),
                "ref" to (ref?.let { Json.str(it) } ?: Json.NULL),
            ),
        )

    fun sessionAccept(sessionId: String, capabilities: Capabilities, stream: StreamSpec, id: String? = null): Envelope =
        Envelope(
            type = MessageType.SESSION_ACCEPT,
            id = id,
            sessionId = sessionId,
            payload = Json.obj("capabilities" to capabilities.toJson(), "stream" to stream.toJson()),
        )

    fun sessionReject(sessionId: String, reason: String, detail: String? = null, id: String? = null): Envelope {
        require(reason in setOf("user_denied", "busy", "unsupported")) { "invalid reject reason: $reason" }
        return Envelope(
            type = MessageType.SESSION_REJECT,
            id = id,
            sessionId = sessionId,
            payload = Json.obj("reason" to Json.str(reason), "detail" to (detail?.let { Json.str(it.take(128)) } ?: Json.NULL)),
        )
    }

    fun sessionClose(sessionId: String, reason: String, id: String? = null): Envelope =
        Envelope(
            type = MessageType.SESSION_CLOSE,
            id = id,
            sessionId = sessionId,
            payload = Json.obj("reason" to Json.str(reason)),
        )

    fun modeState(sessionId: String, state: ModeStatePayload, id: String? = null): Envelope =
        Envelope(type = MessageType.MODE_STATE, id = id, sessionId = sessionId, payload = state.toJson())

    fun streamState(sessionId: String, state: StreamState, id: String? = null): Envelope =
        Envelope(type = MessageType.STREAM_STATE, id = id, sessionId = sessionId, payload = state.toJson())
}
