package com.remotedesktop.core.controller

import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.Capabilities
import com.remotedesktop.core.protocol.Envelope
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FrameCodec
import com.remotedesktop.core.protocol.FrameHeader
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.JsonValue
import com.remotedesktop.core.protocol.MessageType
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.Protocol
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.StreamSpec
import com.remotedesktop.core.protocol.StreamState
import com.remotedesktop.core.protocol.TextInjection
import kotlin.math.roundToInt

/**
 * Controller-side platform identifiers sent in `POST /api/v1/pairing/claim` and
 * `hello.client.platform` (PROTOCOL §4.5 / §5.1). The phone app claims as `"android"`;
 * the TV app claims as `"android_tv"`.
 */
object ControllerPlatform {
    const val ANDROID = "android"
    const val ANDROID_TV = "android_tv"
    const val IOS = "ios"
    val KNOWN: List<String> = listOf("web", "ios", "windows", "macos", "linux", ANDROID, ANDROID_TV)
}

/** Controller credentials issued by `POST /api/v1/pairing/claim` (`ctl_...` id + `rdt_...` token). */
data class ControllerCredentials(
    val controllerId: String,
    val controllerToken: String,
) {
    fun validate() {
        if (!Protocol.CONTROLLER_ID_REGEX.matches(controllerId)) {
            throw ProtocolException(ErrorCode.INTERNAL, "malformed controller_id")
        }
        if (!Protocol.TOKEN_REGEX.matches(controllerToken)) {
            throw ProtocolException(ErrorCode.INTERNAL, "malformed controller token")
        }
    }

    companion object {
        fun isValid(controllerId: String, controllerToken: String): Boolean =
            Protocol.CONTROLLER_ID_REGEX.matches(controllerId) && Protocol.TOKEN_REGEX.matches(controllerToken)
    }
}

/**
 * One host visible to a controller from `GET /api/v1/controller/pairings` (PROTOCOL §4.6).
 * [source] is `"pairing"` for explicitly paired hosts and `"account"` for other hosts owned
 * by the same relay account; [pairedAt] is null for account-sourced hosts.
 */
data class ControllerHost(
    val deviceId: String,
    val name: String,
    val platform: String,
    val pairedAt: Long? = null,
    val online: Boolean,
    val source: String = ControllerHosts.SOURCE_PAIRING,
)

/** Pure helpers for the `source` field and deterministic host ordering. */
object ControllerHosts {
    const val SOURCE_PAIRING = "pairing"
    const val SOURCE_ACCOUNT = "account"

    /** Unknown/absent values fall back to `"pairing"` (the pre-v1.7 meaning). */
    fun normalizeSource(raw: String?): String =
        if (raw == SOURCE_ACCOUNT) SOURCE_ACCOUNT else SOURCE_PAIRING

    fun sourceLabel(source: String): String = when (normalizeSource(source)) {
        SOURCE_ACCOUNT -> "同账号"
        else -> "已配对"
    }

    /** Online hosts first; ties broken by name, then device id (case-insensitive name). */
    fun sortHosts(hosts: List<ControllerHost>): List<ControllerHost> =
        hosts.sortedWith(
            compareByDescending<ControllerHost> { it.online }
                .thenBy { it.name.lowercase() }
                .thenBy { it.deviceId },
        )

    /**
     * Merge two host lists by deviceId (first occurrence wins unless the later entry has the
     * richer `"pairing"` source), then sort with [sortHosts].
     */
    fun mergeHosts(first: List<ControllerHost>, second: List<ControllerHost>): List<ControllerHost> {
        val byId = LinkedHashMap<String, ControllerHost>()
        for (h in first + second) {
            val prev = byId[h.deviceId]
            byId[h.deviceId] = if (prev == null) {
                h
            } else if (normalizeSource(prev.source) == SOURCE_ACCOUNT && normalizeSource(h.source) == SOURCE_PAIRING) {
                h
            } else {
                prev
            }
        }
        return sortHosts(byId.values.toList())
    }
}

/** Result of `POST /api/v1/pairing/claim`. */
data class ControllerClaimResult(
    val controllerId: String,
    val controllerToken: String,
    val host: ControllerHost,
    val proto: Int = Protocol.VERSION,
) {
    fun credentials(): ControllerCredentials = ControllerCredentials(controllerId, controllerToken)
}

/** Connection / session stage of a [ControllerClient]. */
enum class ControllerStage {
    IDLE,
    CONNECTING,
    HANDSHAKING,
    READY,
    REQUESTING,
    IN_SESSION,
    RECONNECT_WAIT,
    CLOSED,
    FAILED,
}

/** Immutable view of the controller connection. Exposed as `StateFlow<ControllerSnapshot>`. */
data class ControllerSnapshot(
    val stage: ControllerStage = ControllerStage.IDLE,
    val sessionId: String? = null,
    val host: ControllerHost? = null,
    val hostName: String? = null,
    val hostPlatform: String? = null,
    val capabilities: Capabilities? = null,
    val stream: StreamSpec? = null,
    val streamState: StreamState? = null,
    val frameSeq: Long = 0,
    val dropped: Long = 0,
    val lastErrorCode: String? = null,
    val lastErrorMessage: String? = null,
    val reconnectAttempt: Int = 0,
) {
    val inSession: Boolean get() = stage == ControllerStage.IN_SESSION && sessionId != null

    val canSendInput: Boolean get() = inSession && capabilities != null

    /** True when the host declared no pointer / keys / text (watch-only session). */
    val watchOnly: Boolean
        get() {
            val input = capabilities?.input ?: return false
            return input.pointer.isEmpty() && input.keys.isEmpty() && input.text == TextInjection.NONE
        }
}

/** One validated RD binary frame: header + raw JPEG payload. */
class ControllerFrame(
    val header: FrameHeader,
    val jpeg: ByteArray,
) {
    val seq: Long get() = header.seq
    val width: Int get() = header.width
    val height: Int get() = header.height
    val isKeyframe: Boolean get() = header.isKeyframe
}

/** Binary frame decoding: validate the 24-byte RD header and extract the JPEG payload. */
object ControllerFrames {
    /** @throws com.remotedesktop.core.protocol.FrameException when the frame is malformed. */
    fun decode(data: ByteArray): ControllerFrame {
        val header = FrameCodec.validate(data)
        return ControllerFrame(header, data.copyOfRange(FrameCodec.FRAME_HEADER_LEN, data.size))
    }

    fun tryDecode(data: ByteArray): ControllerFrame? = try {
        decode(data)
    } catch (e: Exception) {
        null
    }
}

/** Outbound controller message builders (PROTOCOL §5). */
object ControllerMessages {
    fun hello(
        controllerId: String,
        token: String,
        clientName: String,
        platform: String,
        version: String? = null,
        id: String? = "h-1",
    ): Envelope {
        val client = LinkedHashMap<String, JsonValue>()
        client["name"] = Json.str(clientName)
        client["platform"] = Json.str(platform)
        version?.let { client["version"] = Json.str(it) }
        return Envelope(
            type = MessageType.HELLO,
            id = id,
            payload = Json.obj(
                "proto" to Json.num(Protocol.VERSION),
                "role" to Json.str("controller"),
                "controller_id" to Json.str(controllerId),
                "token" to Json.str(token),
                "client" to JsonValue.Obj(client),
            ),
        )
    }

    fun sessionRequest(hostDeviceId: String, preset: Preset = Preset.BALANCED, id: String): Envelope =
        Envelope(
            type = MessageType.SESSION_REQUEST,
            id = id,
            payload = Json.obj(
                "host_device_id" to Json.str(hostDeviceId),
                "stream" to Json.obj("preset" to Json.str(preset.wire)),
            ),
        )

    fun sessionClose(sessionId: String, reason: String = "user_closed", id: String? = null): Envelope =
        Envelope(
            type = MessageType.SESSION_CLOSE,
            id = id,
            sessionId = sessionId,
            payload = Json.obj("reason" to Json.str(reason)),
        )

    fun input(sessionId: String, id: String, action: InputAction): Envelope =
        Envelope(
            type = MessageType.INPUT,
            id = id,
            sessionId = sessionId,
            payload = Json.obj("action" to action.toJson()),
        )

    /**
     * `stream.configure`: all fields optional on the wire, at least one must be present.
     * Explicit overrides are clamped to the protocol hard limits (PROTOCOL §9).
     */
    fun streamConfigure(
        sessionId: String,
        id: String,
        preset: Preset? = null,
        fps: Int? = null,
        longEdge: Int? = null,
        quality: Int? = null,
        maxBitrateKbps: Int? = null,
    ): Envelope {
        require(preset != null || fps != null || longEdge != null || quality != null || maxBitrateKbps != null) {
            "stream.configure requires at least one field"
        }
        val fields = LinkedHashMap<String, JsonValue>()
        preset?.let { fields["preset"] = Json.str(it.wire) }
        fps?.let { fields["fps"] = Json.num(it.coerceIn(StreamSpec.FPS_MIN, StreamSpec.FPS_MAX)) }
        longEdge?.let { fields["long_edge"] = Json.num(it.coerceIn(StreamSpec.LONG_EDGE_MIN, StreamSpec.LONG_EDGE_MAX)) }
        quality?.let { fields["quality"] = Json.num(it.coerceIn(StreamSpec.QUALITY_MIN, StreamSpec.QUALITY_MAX)) }
        maxBitrateKbps?.let { fields["max_bitrate_kbps"] = Json.num(it.coerceIn(StreamSpec.MAX_BITRATE_KBPS_MIN, StreamSpec.MAX_BITRATE_KBPS_MAX)) }
        return Envelope(
            type = MessageType.STREAM_CONFIGURE,
            id = id,
            sessionId = sessionId,
            payload = JsonValue.Obj(fields),
        )
    }
}

/** Parse inbound `stream.state` payload (PROTOCOL §9). */
fun parseControllerStreamState(payload: JsonValue.Obj): StreamState {
    val preset = payload.string("preset") ?: "custom"
    val fps = payload.int("fps") ?: 0
    val longEdge = payload.int("long_edge") ?: 0
    val quality = payload.int("quality") ?: 0
    val maxBitrateKbps = payload.int("max_bitrate_kbps") ?: 0
    return StreamState(
        spec = StreamSpec(preset, longEdge, fps, quality, maxBitrateKbps),
        actualFps = payload.double("actual_fps") ?: 0.0,
        frameSeq = payload.long("frame_seq") ?: 0,
        dropped = payload.long("dropped") ?: 0,
        adaptive = payload.string("adaptive") ?: "none",
        maxBitrateKbps = maxBitrateKbps,
        actualKbps = payload.int("actual_kbps") ?: 0,
    )
}

/**
 * Pure pointer/key/text mapping and capability gating for controller UIs.
 * Coordinates are normalized to [0,1] (PROTOCOL §5.6); nothing here touches Android.
 */
object ControllerInput {
    /** Pixels of a touch swipe that translate to one scroll notch. */
    const val SCROLL_STEP_PX: Double = 48.0

    const val POINTER_MOVE = "move"
    const val POINTER_CLICK = "click"
    const val POINTER_DOWN = "down"
    const val POINTER_UP = "up"
    const val POINTER_SCROLL = "scroll"
    const val POINTER_DRAG = "drag"

    fun clampUnit(v: Double): Double = if (v.isNaN()) 0.0 else v.coerceIn(0.0, 1.0)

    /** Pixel position inside a [width] x [height] view → normalized (x, y), clamped to [0,1]. */
    fun normalize(x: Double, y: Double, width: Int, height: Int): Pair<Double, Double> {
        if (width <= 0 || height <= 0) return 0.0 to 0.0
        return clampUnit(x / width.toDouble()) to clampUnit(y / height.toDouble())
    }

    fun pointerEnabled(caps: Capabilities?, kind: String): Boolean =
        caps != null && caps.input.pointer.contains(kind)

    fun keyEnabled(caps: Capabilities?, code: String): Boolean =
        caps != null && InputAction.KEY_CODES.contains(code) && caps.input.keys.contains(code)

    fun textEnabled(caps: Capabilities?): Boolean =
        caps != null && caps.input.text != TextInjection.NONE

    /** Key codes supported by the host, in protocol order. */
    fun supportedKeys(caps: Capabilities?): List<String> =
        InputAction.KEY_CODES.filter { keyEnabled(caps, it) }

    fun tap(x: Double, y: Double, width: Int, height: Int, caps: Capabilities?): InputAction.PointerClick? {
        if (!pointerEnabled(caps, POINTER_CLICK)) return null
        val (nx, ny) = normalize(x, y, width, height)
        return InputAction.PointerClick(nx, ny)
    }

    fun drag(
        fromX: Double,
        fromY: Double,
        toX: Double,
        toY: Double,
        width: Int,
        height: Int,
        durationMs: Int = InputAction.DRAG_DEFAULT_MS,
        caps: Capabilities?,
    ): InputAction.PointerDrag? {
        if (!pointerEnabled(caps, POINTER_DRAG)) return null
        val (fx, fy) = normalize(fromX, fromY, width, height)
        val (tx, ty) = normalize(toX, toY, width, height)
        return InputAction.PointerDrag(
            fromX = fx,
            fromY = fy,
            toX = tx,
            toY = ty,
            durationMs = durationMs.coerceIn(InputAction.DRAG_MIN_MS, InputAction.DRAG_MAX_MS),
        )
    }

    /** Wire scroll action with explicit notches (`delta_y > 0` = scroll down). */
    fun scroll(
        x: Double,
        y: Double,
        width: Int,
        height: Int,
        deltaX: Int,
        deltaY: Int,
        caps: Capabilities?,
    ): InputAction.PointerScroll? {
        if (!pointerEnabled(caps, POINTER_SCROLL)) return null
        val dx = deltaX.coerceIn(-InputAction.MAX_SCROLL_DELTA, InputAction.MAX_SCROLL_DELTA)
        val dy = deltaY.coerceIn(-InputAction.MAX_SCROLL_DELTA, InputAction.MAX_SCROLL_DELTA)
        if (dx == 0 && dy == 0) return null
        val (nx, ny) = normalize(x, y, width, height)
        return InputAction.PointerScroll(nx, ny, dx, dy)
    }

    /**
     * Touch swipe → scroll notches: dragging the finger up (negative dy) scrolls content down
     * (`delta_y > 0`). Non-zero pixel input always yields at least one notch.
     */
    fun swipeScroll(
        x: Double,
        y: Double,
        width: Int,
        height: Int,
        dxPx: Double,
        dyPx: Double,
        caps: Capabilities?,
        stepPx: Double = SCROLL_STEP_PX,
    ): InputAction.PointerScroll? {
        val step = if (stepPx <= 0.0) SCROLL_STEP_PX else stepPx
        fun notch(px: Double): Int {
            if (px == 0.0 || px.isNaN()) return 0
            val raw = (-px / step).roundToInt()
            val min = if (px > 0) -1 else 1
            return if (raw == 0) min else raw.coerceIn(-InputAction.MAX_SCROLL_DELTA, InputAction.MAX_SCROLL_DELTA)
        }
        return scroll(x, y, width, height, notch(dxPx), notch(dyPx), caps)
    }

    fun key(code: String, caps: Capabilities?): InputAction.Key? =
        if (keyEnabled(caps, code)) InputAction.Key(code) else null

    fun text(text: String, caps: Capabilities?): InputAction.Text? {
        if (!textEnabled(caps)) return null
        return try {
            InputAction.validateText(text)
            InputAction.Text(text)
        } catch (e: ActionError) {
            null
        }
    }
}

/**
 * Token-bucket style limiter for `input` messages: sustains [maxPerSec] per second with a
 * [burst] allowance, mirroring PROTOCOL §6.1 (60 msg/s, burst 120). Pure logic; inject a
 * monotonic nanosecond clock in tests.
 */
class ControllerInputLimiter(
    private val maxPerSec: Int = Protocol.MAX_INPUT_MSG_PER_SEC,
    private val burst: Int = Protocol.INPUT_BURST,
    private val nanoClock: () -> Long = { System.nanoTime() },
) {
    private var tokens: Double = burst.toDouble()
    private var lastNs: Long = nanoClock()

    @Synchronized
    fun tryAcquire(): Boolean {
        val now = nanoClock()
        val elapsedNs = (now - lastNs).coerceAtLeast(0L)
        lastNs = now
        tokens = (tokens + elapsedNs * maxPerSec / 1_000_000_000.0).coerceAtMost(burst.toDouble())
        if (tokens < 1.0) return false
        tokens -= 1.0
        return true
    }

    @Synchronized
    fun reset() {
        tokens = burst.toDouble()
        lastNs = nanoClock()
    }
}
