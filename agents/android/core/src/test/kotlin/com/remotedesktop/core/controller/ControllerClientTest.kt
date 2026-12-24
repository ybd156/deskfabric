package com.remotedesktop.core.controller

import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.BackendCapabilities
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.CaptureBackendKind
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.protocol.Capabilities
import com.remotedesktop.core.protocol.Envelope
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FrameCodec
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.JsonValue
import com.remotedesktop.core.protocol.KeyInjection
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.Protocol
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.SessionOpened
import com.remotedesktop.core.protocol.StreamSpec
import com.remotedesktop.core.protocol.TextInjection
import com.remotedesktop.core.ws.FakeTransport
import com.remotedesktop.core.ws.ManualScheduler
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class ControllerClientTest {

    private val ctlId = "ctl_0123456789abcdef"
    private val token = "rdt_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopq"
    private val hostId = "dev_0123456789abcdef"
    private val sid = "ses_0123456789abcdef"

    private fun caps(
        pointer: List<String> = listOf("move", "click", "down", "up", "scroll", "drag"),
        keys: List<String> = listOf("Enter", "Back", "Home", "Escape", "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter"),
        text: String = TextInjection.ROOT_INPUT,
    ): Capabilities = Capabilities(
        backend = BackendCapabilities(Mode.AUTO, BackendKind.ROOT, true, null, false),
        capture = CaptureCapabilities(CaptureBackendKind.ROOT_SCREENCAP, 10, 1280, false),
        input = InputCapabilities(pointer, keys, KeyInjection.ROOT_INPUT, text),
    )

    private fun helloOk(role: String = "controller", controllerId: String = ctlId): String = Envelope(
        type = "hello.ok",
        id = "h-1",
        payload = Json.obj(
            "proto" to Json.num(1),
            "role" to Json.str(role),
            "controller_id" to Json.str(controllerId),
            "server_time" to Json.num(1_000L),
            "limits" to Json.obj(
                "hello_timeout_ms" to Json.num(5_000L),
                "heartbeat_interval_ms" to Json.num(15_000L),
                "heartbeat_timeout_ms" to Json.num(45_000L),
                "invite_timeout_ms" to Json.num(30_000L),
                "max_control_bytes" to Json.num(65_536L),
                "max_frame_bytes" to Json.num(4_194_304L),
                "max_input_msg_per_sec" to Json.num(60L),
            ),
        ),
    ).encode()

    private fun sessionOpened(
        sessionId: String = sid,
        pointer: List<String> = listOf("move", "click", "down", "up", "scroll", "drag"),
        keys: List<String> = listOf("Enter", "Back", "Home", "Escape", "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter"),
        text: String = TextInjection.ROOT_INPUT,
    ): String = Envelope(
        type = "session.opened",
        sessionId = sessionId,
        payload = Json.obj(
            "host" to Json.obj("name" to Json.str("Pixel 8"), "platform" to Json.str("android_phone")),
            "controller" to Json.obj("name" to Json.str("Test"), "platform" to Json.str("android_tv")),
            "capabilities" to caps(pointer, keys, text).toJson(),
            "stream" to Json.obj(
                "preset" to Json.str("balanced"),
                "long_edge" to Json.num(960),
                "fps" to Json.num(8),
                "quality" to Json.num(60),
            ),
        ),
    ).encode()

    private fun errorEnvelope(code: String, message: String, retryable: Boolean = true): String = Envelope(
        type = "error",
        payload = Json.obj(
            "code" to Json.str(code),
            "message" to Json.str(message),
            "retryable" to Json.bool(retryable),
        ),
    ).encode()

    private fun sessionClosed(sessionId: String = sid, reason: String, detail: String? = null): String {
        val fields = LinkedHashMap<String, JsonValue>()
        fields["reason"] = Json.str(reason)
        detail?.let { fields["detail"] = Json.str(it) }
        return Envelope(type = "session.closed", sessionId = sessionId, payload = JsonValue.Obj(fields)).encode()
    }

    private inner class Harness {
        val scheduler = ManualScheduler(startMs = 1_000_000L)
        val transports = ArrayList<FakeTransport>()
        val states = ArrayList<ControllerSnapshot>()
        val errors = ArrayList<Pair<String?, String>>()
        val frames = ArrayList<ControllerFrame>()
        val client: ControllerClient

        init {
            val rest = ControllerRestClient("http://127.0.0.1:27183", token = null)
            client = ControllerClient(
                rest = rest,
                credentials = ControllerCredentials(ctlId, token),
                clientName = "Test",
                platform = ControllerPlatform.ANDROID_TV,
                transportFactory = { FakeTransport().also { transports += it } },
                schedulerFactory = { scheduler },
                clock = { scheduler.now },
                nanoClock = { scheduler.now * 1_000_000L },
                backoffMs = { ControllerClient.backoffBaseMs(it) },
            )
            client.listener = object : ControllerClient.Listener {
                override fun onState(state: ControllerSnapshot) {
                    states += state
                }

                override fun onFrame(frame: ControllerFrame) {
                    frames += frame
                }

                override fun onError(code: String?, message: String) {
                    errors += code to message
                }
            }
        }

        val transport: FakeTransport get() = transports.last()

        fun sent(): List<Envelope> = transport.sentTexts.map { Envelope.parse(it) }

        fun connectHandshaking(): FakeTransport {
            client.connect()
            return transport
        }

        fun connectReady(): FakeTransport {
            client.connect()
            transport.receiveText(helloOk())
            return transport
        }

        fun openSession(
            pointer: List<String> = listOf("move", "click", "down", "up", "scroll", "drag"),
            keys: List<String> = listOf("Enter", "Back", "Home", "Escape", "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter"),
            text: String = TextInjection.ROOT_INPUT,
        ) {
            transport.receiveText(sessionOpened(pointer = pointer, keys = keys, text = text))
        }
    }

    // ---- connect / hello -------------------------------------------------------------------

    @Test
    fun connectSendsControllerHelloAndReachesReady() {
        val h = Harness()
        val t = h.connectHandshaking()
        assertEquals(ControllerStage.HANDSHAKING, h.client.currentState.stage)
        assertEquals("ws://127.0.0.1:27183/ws", t.connectedUrl)

        val hello = h.sent().single()
        assertEquals("hello", hello.type)
        assertEquals(Protocol.VERSION, hello.payload.int("proto"))
        assertEquals("controller", hello.payload.string("role"))
        assertEquals(ctlId, hello.payload.string("controller_id"))
        assertEquals(token, hello.payload.string("token"))
        assertEquals("Test", hello.payload.obj("client")!!.string("name"))
        assertEquals("android_tv", hello.payload.obj("client")!!.string("platform"))

        t.receiveText(helloOk())
        assertEquals(ControllerStage.READY, h.client.currentState.stage)
        assertFalse(h.client.currentState.inSession)
        assertTrue(h.errors.isEmpty())
    }

    @Test
    fun helloOkWithWrongRoleFailsFatalWithoutReconnect() {
        val h = Harness()
        val t = h.connectHandshaking()
        t.receiveText(helloOk(role = "host"))
        assertEquals(ControllerStage.FAILED, h.client.currentState.stage)
        assertEquals(ErrorCode.FORBIDDEN.wire, h.client.currentState.lastErrorCode)
        h.scheduler.advance(60_000)
        assertEquals(1, h.transports.size)
    }

    @Test
    fun helloTimeoutTriggersReconnectAndReRequestsRememberedSession() {
        val h = Harness()
        h.connectHandshaking()
        assertTrue(h.client.requestSession(hostId))
        assertEquals(ControllerStage.HANDSHAKING, h.client.currentState.stage)
        assertEquals(1, h.sent().size) // hello only; session.request waits for hello.ok

        h.scheduler.advance(5_000)
        assertEquals(ControllerStage.RECONNECT_WAIT, h.client.currentState.stage)
        assertEquals(1, h.client.currentState.reconnectAttempt)
        assertTrue(h.transports[0].cancelled)

        h.scheduler.advance(500)
        assertEquals(2, h.transports.size)
        val second = h.transports[1]
        assertEquals(ControllerStage.HANDSHAKING, h.client.currentState.stage)
        assertEquals("hello", Envelope.parse(second.sentTexts.first()).type)

        second.receiveText(helloOk())
        // Remembered session request is sent automatically after hello.ok.
        assertEquals(ControllerStage.REQUESTING, h.client.currentState.stage)
        val req = Envelope.parse(second.sentTexts.last())
        assertEquals("session.request", req.type)
        assertEquals(hostId, req.payload.string("host_device_id"))
        assertEquals("balanced", req.payload.obj("stream")!!.string("preset"))
        assertEquals("session.request", second.sentTexts.map { Envelope.parse(it).type }.last())
    }

    @Test
    fun heartbeatSendsPingAndTimesOutWithoutPong() {
        val h = Harness()
        val t = h.connectReady()
        h.client.requestSession(hostId)
        h.openSession()
        assertEquals(ControllerStage.IN_SESSION, h.client.currentState.stage)

        h.scheduler.advance(15_000)
        val ping = Envelope.parse(t.sentTexts.last())
        assertEquals("ping", ping.type)
        assertEquals(h.scheduler.now, ping.payload.long("echo"))

        // 45s after the last pong: ping at 30s, then timeout at 60s.
        h.scheduler.advance(15_000)
        assertEquals(ControllerStage.IN_SESSION, h.client.currentState.stage)
        h.scheduler.advance(15_000)
        assertEquals(ControllerStage.IN_SESSION, h.client.currentState.stage)
        h.scheduler.advance(15_000)
        assertEquals(ControllerStage.RECONNECT_WAIT, h.client.currentState.stage)
        assertEquals(ErrorCode.HEARTBEAT_TIMEOUT.wire, h.client.currentState.lastErrorCode)
        assertTrue(h.client.currentState.sessionId == null)
    }

    @Test
    fun pongKeepsHeartbeatAlive() {
        val h = Harness()
        val t = h.connectReady()
        repeat(6) {
            h.scheduler.advance(15_000)
            t.receiveText(Envelope("pong", payload = Json.obj("echo" to Json.num(h.scheduler.now))).encode())
        }
        assertEquals(ControllerStage.READY, h.client.currentState.stage)
        assertTrue(h.errors.isEmpty())
    }

    @Test
    fun fatalCloseCodeFailsWithoutReconnect() {
        val h = Harness()
        val t = h.connectReady()
        t.serverClose(4002, "auth failed")
        assertEquals(ControllerStage.FAILED, h.client.currentState.stage)
        assertEquals(ErrorCode.AUTH_FAILED.wire, h.client.currentState.lastErrorCode)
        h.scheduler.advance(120_000)
        assertEquals(1, h.transports.size)
        assertEquals("AUTH_FAILED", h.errors.last().first)
    }

    // ---- session flow ----------------------------------------------------------------------

    @Test
    fun sessionRequestAndOpenedEnterSessionWithCapabilities() {
        val h = Harness()
        h.connectReady()
        assertTrue(h.client.requestSession(hostId, Preset.HIGH))
        assertEquals(ControllerStage.REQUESTING, h.client.currentState.stage)

        val req = h.sent().last()
        assertEquals("session.request", req.type)
        assertEquals(hostId, req.payload.string("host_device_id"))
        assertEquals("high", req.payload.obj("stream")!!.string("preset"))

        h.openSession()
        val st = h.client.currentState
        assertEquals(ControllerStage.IN_SESSION, st.stage)
        assertEquals(sid, st.sessionId)
        assertEquals("Pixel 8", st.hostName)
        assertEquals("android_phone", st.hostPlatform)
        assertNotNull(st.capabilities)
        assertTrue(st.capabilities!!.input.keys.contains("DpadCenter"))
        assertEquals(8, st.stream?.fps)
        assertTrue(st.canSendInput)
        assertFalse(st.watchOnly)
        assertTrue(h.client.requestSession(hostId).not()) // already in session
    }

    @Test
    fun sessionRequestErrorDuringRequestingReturnsToReady() {
        val h = Harness()
        val t = h.connectReady()
        h.client.requestSession(hostId)
        t.receiveText(errorEnvelope("HOST_OFFLINE", "host offline"))
        val st = h.client.currentState
        assertEquals(ControllerStage.READY, st.stage)
        assertEquals("HOST_OFFLINE", st.lastErrorCode)
        assertEquals("host offline", st.lastErrorMessage)
        assertEquals("HOST_OFFLINE", h.errors.last().first)
    }

    @Test
    fun sessionOpenedWithMissingCapabilitiesIsNotSendable() {
        val h = Harness()
        val t = h.connectReady()
        h.client.requestSession(hostId)
        // session.opened without capabilities: host still opening the capture backend.
        t.receiveText(
            Envelope(
                type = "session.opened",
                sessionId = sid,
                payload = Json.obj(
                    "host" to Json.obj("name" to Json.str("Pixel 8"), "platform" to Json.str("android_phone")),
                    "controller" to Json.obj("name" to Json.str("Test"), "platform" to Json.str("android_tv")),
                ),
            ).encode()
        )
        val st = h.client.currentState
        assertEquals(ControllerStage.IN_SESSION, st.stage)
        assertNull(st.capabilities)
        assertFalse(st.canSendInput)
        assertFalse(st.watchOnly) // no declared input capabilities at all
        assertFalse(h.client.sendTap(10.0, 10.0, 100, 100))
    }

    @Test
    fun closeSessionSendsSessionCloseAndReturnsToReady() {
        val h = Harness()
        h.connectReady()
        h.client.requestSession(hostId)
        h.openSession()
        assertTrue(h.client.closeSession())
        val env = h.sent().last()
        assertEquals("session.close", env.type)
        assertEquals(sid, env.sessionId)
        assertEquals("user_closed", env.payload.string("reason"))
        val st = h.client.currentState
        assertEquals(ControllerStage.READY, st.stage)
        assertNull(st.sessionId)
        assertNull(st.capabilities)

        // Echoed user_closed is silent; a host-initiated close reports an error.
        h.transport.receiveText(sessionClosed(reason = "user_closed"))
        assertTrue(h.errors.isEmpty())

        h.client.requestSession(hostId)
        h.openSession()
        h.transport.receiveText(sessionClosed(reason = "host_closed", detail = "screen locked"))
        assertEquals(ControllerStage.READY, h.client.currentState.stage)
        assertEquals("host_closed", h.errors.last().first)
        assertTrue(h.errors.last().second.contains("host_closed"))
    }

    @Test
    fun streamStateAndModeStateUpdateSnapshot() {
        val h = Harness()
        val t = h.connectReady()
        h.client.requestSession(hostId)
        h.openSession()

        t.receiveText(
            Envelope(
                type = "stream.state",
                sessionId = sid,
                payload = Json.obj(
                    "preset" to Json.str("high"),
                    "long_edge" to Json.num(1280),
                    "fps" to Json.num(12),
                    "quality" to Json.num(70),
                    "actual_fps" to Json.num(11.5),
                    "frame_seq" to Json.num(41L),
                    "dropped" to Json.num(2L),
                    "adaptive" to Json.str("fps"),
                ),
            ).encode()
        )
        var st = h.client.currentState
        assertEquals("high", st.stream?.preset)
        assertEquals(1280, st.stream?.longEdge)
        assertEquals(11.5, st.streamState?.actualFps ?: 0.0, 0.0001)
        assertEquals("fps", st.streamState?.adaptive)
        assertEquals(41L, st.frameSeq)
        assertEquals(2L, st.dropped)

        t.receiveText(
            Envelope(
                type = "mode.state",
                sessionId = sid,
                payload = Json.obj(
                    "requested" to Json.str("auto"),
                    "active" to Json.str("root"),
                    "root_available" to Json.bool(true),
                    "fallback_reason" to Json.NULL,
                    "remote_switch_allowed" to Json.bool(false),
                    "since" to Json.num(1L),
                    "capabilities" to caps(keys = listOf("Back")).toJson(),
                ),
            ).encode()
        )
        st = h.client.currentState
        assertEquals(listOf("Back"), st.capabilities?.input?.keys)
    }

    // ---- frames ----------------------------------------------------------------------------

    @Test
    fun binaryFramesDecodeToJpegAndGapsCountAsDropped() {
        val h = Harness()
        val t = h.connectReady()
        h.client.requestSession(hostId)
        h.openSession()
        val jpeg1 = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0x01, 0x02, 0x03, 0xFF.toByte(), 0xD9.toByte())
        val jpeg3 = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0x04, 0x05, 0x06, 0xFF.toByte(), 0xD9.toByte())

        t.receiveBinary(FrameCodec.build(seq = 1, captureTsMs = 111, width = 640, height = 360, jpeg = jpeg1))
        assertEquals(1, h.frames.size)
        val f = h.frames.single()
        assertEquals(1L, f.seq)
        assertEquals(640, f.width)
        assertEquals(360, f.height)
        assertTrue(f.isKeyframe)
        assertEquals(111L, f.header.captureTsMs)
        assertTrue(jpeg1.contentEquals(f.jpeg))
        assertEquals(1L, h.client.currentState.frameSeq)

        t.receiveBinary(FrameCodec.build(seq = 3, captureTsMs = 222, width = 640, height = 360, jpeg = jpeg3))
        assertEquals(2, h.frames.size)
        assertEquals(3L, h.client.currentState.frameSeq)
        assertEquals(1L, h.client.currentState.dropped)
    }

    @Test
    fun binaryFramesAreIgnoredWhenNoSession() {
        val h = Harness()
        val t = h.connectReady()
        // Valid frame (24-byte header + minimal FF D8 ... FF D9 JPEG), but no session is open yet.
        t.receiveBinary(FrameCodec.build(1, 10, 64, 64, byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 1, 2, 0xFF.toByte(), 0xD9.toByte())))
        assertTrue(h.frames.isEmpty())
        assertEquals(0L, h.client.currentState.frameSeq)
        assertTrue(h.errors.isEmpty())
    }

    @Test
    fun malformedBinaryFrameIsReportedWithoutBreakingSession() {
        val h = Harness()
        val t = h.connectReady()
        h.client.requestSession(hostId)
        h.openSession()
        t.receiveBinary(ByteArray(40) { 0x7F })
        assertTrue(h.frames.isEmpty())
        assertEquals(ControllerStage.IN_SESSION, h.client.currentState.stage)
        assertEquals(1, h.errors.size)
        assertNotNull(h.errors[0].first)
        // A valid frame still arrives afterwards.
        t.receiveBinary(FrameCodec.build(1, 10, 64, 64, byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 1, 2, 0xFF.toByte(), 0xD9.toByte())))
        assertEquals(1, h.frames.size)
    }

    // ---- input + capabilities --------------------------------------------------------------

    @Test
    fun inputIsGatedByCapabilitiesAndWireValidated() {
        val h = Harness()
        val t = h.connectReady()
        h.client.requestSession(hostId)
        h.openSession(pointer = listOf("click"), keys = listOf("Enter", "Back"), text = TextInjection.NONE)

        assertFalse(h.client.sendKey("Home")) // not in host keys
        assertFalse(h.client.sendText("hello")) // text injection disabled by host
        assertFalse(h.client.sendDrag(10.0, 10.0, 50.0, 50.0, 200, 200)) // drag not in host pointer

        assertTrue(h.client.sendKey("Enter"))
        val keyEnv = h.sent().last()
        assertEquals("input", keyEnv.type)
        assertEquals(sid, keyEnv.sessionId)
        val keyAction = keyEnv.payload.obj("action")!!
        assertEquals("key", keyAction.string("kind"))
        assertEquals("Enter", keyAction.string("code"))
        assertEquals("press", keyAction.string("action"))

        assertTrue(h.client.sendTap(100.0, 50.0, 200, 100))
        val tapAction = h.sent().last().payload.obj("action")!!
        assertEquals("pointer.click", tapAction.string("kind"))
        assertEquals(0.5, tapAction.double("x") ?: -1.0, 0.0001)
        assertEquals(0.5, tapAction.double("y") ?: -1.0, 0.0001)

        // Out-of-range pointer coordinates are clamped, never sent raw.
        h.openSession(pointer = listOf("click", "drag", "scroll"), keys = listOf("Enter"), text = TextInjection.SENDINPUT)
        assertTrue(h.client.sendTap(-50.0, 9999.0, 200, 100))
        val clamped = h.sent().last().payload.obj("action")!!
        assertEquals(0.0, clamped.double("x") ?: -1.0, 0.0001)
        assertEquals(1.0, clamped.double("y") ?: -1.0, 0.0001)

        assertTrue(h.client.sendText("hello world"))
        val textAction = h.sent().last().payload.obj("action")!!
        assertEquals("text", textAction.string("kind"))
        assertEquals("hello world", textAction.string("text"))

        assertTrue(h.client.sendDrag(0.0, 0.0, 100.0, 100.0, 100, 100, durationMs = 5))
        val dragAction = h.sent().last().payload.obj("action")!!
        assertEquals("pointer.drag", dragAction.string("kind"))
        assertEquals(InputAction.DRAG_MIN_MS, dragAction.int("duration_ms"))

        assertTrue(h.client.sendSwipeScroll(50.0, 50.0, 100, 100, 0.0, -96.0))
        val scrollAction = h.sent().last().payload.obj("action")!!
        assertEquals("pointer.scroll", scrollAction.string("kind"))
        assertEquals(2, scrollAction.int("delta_y"))
    }

    @Test
    fun invalidInputActionThrowsActionError() {
        val h = Harness()
        h.connectReady()
        h.client.requestSession(hostId)
        h.openSession()
        assertThrows(ActionError::class.java) {
            h.client.sendInput(InputAction.PointerScroll(0.5, 0.5, 0, 0))
        }
        assertThrows(ActionError::class.java) {
            h.client.sendInput(InputAction.PointerClick(1.5, 0.5))
        }
    }

    @Test
    fun inputRateLimiterBlocksBurstThenRecovers() {
        val h = Harness()
        h.connectReady()
        h.client.requestSession(hostId)
        h.openSession()
        var accepted = 0
        repeat(Protocol.INPUT_BURST + 10) {
            if (h.client.sendTap(10.0, 10.0, 100, 100)) accepted++
        }
        assertEquals(Protocol.INPUT_BURST, accepted)
        // One second of virtual time refills maxPerSec tokens (60).
        h.scheduler.advance(1_000)
        var second = 0
        repeat(100) {
            if (h.client.sendTap(10.0, 10.0, 100, 100)) second++
        }
        assertEquals(Protocol.MAX_INPUT_MSG_PER_SEC, second)
    }

    @Test
    fun streamConfigureClampsExplicitFieldsAndRequiresSession() {
        val h = Harness()
        h.connectReady()
        assertFalse(h.client.configureStream(preset = Preset.LOW))

        h.client.requestSession(hostId)
        h.openSession()
        assertFalse(h.client.configureStream()) // nothing to configure
        assertTrue(h.client.configureStream(fps = 999, longEdge = 100, quality = 999, maxBitrateKbps = 999_999))
        val p = h.sent().last()
        assertEquals("stream.configure", p.type)
        assertEquals(sid, p.sessionId)
        assertEquals(StreamSpec.FPS_MAX, p.payload.int("fps"))
        assertEquals(StreamSpec.LONG_EDGE_MIN, p.payload.int("long_edge"))
        assertEquals(StreamSpec.QUALITY_MAX, p.payload.int("quality"))
        assertEquals(StreamSpec.MAX_BITRATE_KBPS_MAX, p.payload.int("max_bitrate_kbps"))
        assertFalse(p.payload.has("preset"))

        // standard high-refresh fps values pass through unchanged
        assertTrue(h.client.configureStream(fps = 165))
        assertEquals(165, h.sent().last().payload.int("fps"))

        assertTrue(h.client.configureStream(preset = Preset.HIGH))
        assertEquals("high", h.sent().last().payload.string("preset"))
    }

    @Test
    fun requestSessionRejectsInvalidHostId() {
        val h = Harness()
        h.connectReady()
        val ex = assertThrows(ProtocolException::class.java) { h.client.requestSession("not-a-device") }
        assertEquals(ErrorCode.INVALID_REQUEST, ex.code)
        assertThrows(ProtocolException::class.java) { h.client.requestSession("dev_XYZ") }
    }

    @Test
    fun disconnectEndsInClosedAndStopsReconnect() {
        val h = Harness()
        val t = h.connectReady()
        h.client.requestSession(hostId)
        h.openSession()
        h.client.disconnect()
        assertEquals(ControllerStage.CLOSED, h.client.currentState.stage)
        assertNotNull(t.closedWith)
        h.scheduler.advance(60_000)
        assertEquals(1, h.transports.size)
        assertNull(h.client.currentState.sessionId)
    }

    @Test
    fun transportFailureReconnectsWithCappedExponentialBackoff() {
        assertEquals(500L, ControllerClient.backoffBaseMs(1))
        assertEquals(1_000L, ControllerClient.backoffBaseMs(2))
        assertEquals(2_000L, ControllerClient.backoffBaseMs(3))
        assertEquals(4_000L, ControllerClient.backoffBaseMs(4))
        assertEquals(8_000L, ControllerClient.backoffBaseMs(5))
        assertEquals(10_000L, ControllerClient.backoffBaseMs(6))
        assertEquals(10_000L, ControllerClient.backoffBaseMs(50))

        val h = Harness()
        val t = h.connectReady()
        t.fail(RuntimeException("socket reset"))
        assertEquals(ControllerStage.RECONNECT_WAIT, h.client.currentState.stage)
        assertEquals(1, h.client.currentState.reconnectAttempt)
        h.scheduler.advance(499)
        assertEquals(1, h.transports.size)
        h.scheduler.advance(1)
        assertEquals(2, h.transports.size)
        h.transports[1].fail(RuntimeException("again"))
        assertEquals(2, h.client.currentState.reconnectAttempt)
        h.scheduler.advance(999)
        assertEquals(2, h.transports.size)
        h.scheduler.advance(1)
        assertEquals(3, h.transports.size)
    }

    // ---- REST pure parsing -----------------------------------------------------------------

    @Test
    fun restUrlConversion() {
        assertEquals("ws://127.0.0.1:27183/ws", ControllerRestClient.wsUrlFor("http://127.0.0.1:27183"))
        assertEquals("ws://relay.example.com/ws", ControllerRestClient.wsUrlFor("http://relay.example.com/"))
        assertEquals("wss://relay.example.com/ws", ControllerRestClient.wsUrlFor("https://relay.example.com"))
        assertEquals("wss://relay.example.com/ws", ControllerRestClient.wsUrlFor("https://relay.example.com:443/"))
        assertEquals("ws://relay.example.com:8080/ws", ControllerRestClient.wsUrlFor("http://relay.example.com:8080/base/"))
    }

    @Test
    fun claimResponseParsingValidatesCredentialFormats() {
        val good = """
            {"proto":1,"controller_id":"$ctlId","controller_token":"$token",
             "host":{"device_id":"$hostId","name":"Pixel 8","platform":"android_phone","paired_at":1700000000,"online":true}}
        """.trimIndent()
        val res = ControllerRestClient.parseClaimResponse(good)
        assertEquals(ctlId, res.controllerId)
        assertEquals(token, res.controllerToken)
        assertEquals(hostId, res.host.deviceId)
        assertEquals("Pixel 8", res.host.name)
        assertTrue(res.host.online)
        assertEquals(ctlId, res.credentials().controllerId)

        val badToken = good.replace(token, "rdt_short")
        assertThrows(ProtocolException::class.java) { ControllerRestClient.parseClaimResponse(badToken) }
        val badId = good.replace(ctlId, "ctl_xyz")
        assertThrows(ProtocolException::class.java) { ControllerRestClient.parseClaimResponse(badId) }
        assertThrows(ProtocolException::class.java) { ControllerRestClient.parseClaimResponse("not json") }
        assertThrows(ProtocolException::class.java) { ControllerRestClient.parseClaimResponse("[]") }
        val wrongProto = good.replace("\"proto\":1", "\"proto\":2")
        val ex = assertThrows(ProtocolException::class.java) { ControllerRestClient.parseClaimResponse(wrongProto) }
        assertEquals(ErrorCode.UNSUPPORTED_VERSION, ex.code)
    }

    @Test
    fun pairingsResponseParsingSkipsMalformedHosts() {
        val text = """
            {"hosts":[
              {"device_id":"$hostId","name":"Pixel 8","platform":"android_phone","paired_at":12,"online":true},
              {"device_id":"bogus","name":"Bad"},
              {"name":"No id"},
              "garbage",
              {"device_id":"dev_fedcba9876543210","name":"TV","platform":"android_tv","online":false}
            ]}
        """.trimIndent()
        val hosts = ControllerRestClient.parsePairingsResponse(text)
        assertEquals(2, hosts.size)
        assertEquals("Pixel 8", hosts[0].name)
        assertEquals(12L, hosts[0].pairedAt)
        assertTrue(hosts[0].online)
        assertEquals("pairing", hosts[0].source)
        assertEquals("TV", hosts[1].name)
        assertFalse(hosts[1].online)
        assertNull(hosts[1].pairedAt)
        assertEquals("pairing", hosts[1].source)
        assertTrue(ControllerRestClient.parsePairingsResponse("{}").isEmpty())
    }

    @Test
    fun pairingsResponseParsesAccountSourceAndNullablePairedAt() {
        val text = """
            {"hosts":[
              {"device_id":"dev_0123456789abcdef","name":"Office","platform":"windows","paired_at":null,"online":true,"source":"account"},
              {"device_id":"dev_fedcba9876543210","name":"Home","platform":"macos","paired_at":1700000000000,"online":false,"source":"pairing"},
              {"device_id":"dev_aaaaaaaaaaaaaaaa","name":"Legacy","platform":"linux","online":false}
            ]}
        """.trimIndent()
        val hosts = ControllerRestClient.parsePairingsResponse(text)
        assertEquals(3, hosts.size)
        assertEquals("Office", hosts[0].name)
        assertEquals("account", hosts[0].source)
        assertNull(hosts[0].pairedAt)
        assertTrue(hosts[0].online)
        assertEquals("Home", hosts[1].name)
        assertEquals("pairing", hosts[1].source)
        assertEquals(1700000000000L, hosts[1].pairedAt)
        assertEquals("Legacy", hosts[2].name)
        assertEquals("pairing", hosts[2].source)
        assertNull(hosts[2].pairedAt)
    }

    @Test
    fun controllerSessionResponseParsing() {
        val good = """
            {"controller_id":"$ctlId","controller_token":"$token","proto":1}
        """.trimIndent()
        val res = ControllerRestClient.parseControllerSessionResponse(good)
        assertEquals(ctlId, res.controllerId)
        assertEquals(token, res.controllerToken)
        assertThrows(ProtocolException::class.java) {
            ControllerRestClient.parseControllerSessionResponse(good.replace(token, "rdt_short"))
        }
        assertThrows(ProtocolException::class.java) {
            ControllerRestClient.parseControllerSessionResponse(good.replace("\"proto\":1", "\"proto\":2"))
        }
        assertThrows(ProtocolException::class.java) {
            ControllerRestClient.parseControllerSessionResponse("not json")
        }
    }

    @Test
    fun controllerSessionNameDefaults() {
        assertEquals("iPhone 控制端", ControllerRestClient.sessionName("  iPhone 控制端  ", "ios"))
        assertEquals("Android 控制端", ControllerRestClient.sessionName("   ", "android"))
        assertEquals("iPhone 控制端", ControllerRestClient.sessionName("", "ios"))
        assertEquals(64, ControllerRestClient.sessionName("x".repeat(80), "ios").length)
    }

    @Test
    fun hostSourceHelpersAndOrdering() {
        val account = ControllerHost(
            deviceId = "dev_aaaaaaaaaaaaaaaa", name = "Alpha", platform = "windows",
            pairedAt = null, online = true, source = ControllerHosts.SOURCE_ACCOUNT,
        )
        val paired = ControllerHost(
            deviceId = "dev_bbbbbbbbbbbbbbbb", name = "Beta", platform = "macos",
            pairedAt = 1700000000000L, online = true, source = ControllerHosts.SOURCE_PAIRING,
        )
        val offline = ControllerHost(
            deviceId = "dev_cccccccccccccccc", name = "Aardvark", platform = "linux",
            pairedAt = null, online = false, source = ControllerHosts.SOURCE_ACCOUNT,
        )
        assertEquals("同账号", ControllerHosts.sourceLabel(ControllerHosts.SOURCE_ACCOUNT))
        assertEquals("已配对", ControllerHosts.sourceLabel(ControllerHosts.SOURCE_PAIRING))
        assertEquals(ControllerHosts.SOURCE_PAIRING, ControllerHosts.normalizeSource("unknown"))
        val sorted = ControllerHosts.sortHosts(listOf(offline, paired, account))
        assertEquals(listOf("dev_aaaaaaaaaaaaaaaa", "dev_bbbbbbbbbbbbbbbb", "dev_cccccccccccccccc"), sorted.map { it.deviceId })
        val merged = ControllerHosts.mergeHosts(
            listOf(account),
            listOf(account.copy(source = ControllerHosts.SOURCE_PAIRING)),
        )
        assertEquals(1, merged.size)
        assertEquals(ControllerHosts.SOURCE_PAIRING, merged[0].source)
    }

    @Test
    fun claimValidatesPairingCodeBeforeNetwork() {
        val rest = ControllerRestClient("http://127.0.0.1:1", token = null)
        assertThrows(ProtocolException::class.java) { rest.claim("12345", "Phone", ControllerPlatform.ANDROID) }
        assertThrows(ProtocolException::class.java) { rest.claim("12ab56", "Phone", ControllerPlatform.ANDROID) }
        assertThrows(ProtocolException::class.java) { rest.claim("123456", "Phone", "Bad-Platform") }
        assertThrows(ProtocolException::class.java) { rest.listPairings() } // no token → AUTH_REQUIRED before network
    }

    @Test
    fun controllerCredentialsValidation() {
        assertTrue(ControllerCredentials.isValid(ctlId, token))
        assertFalse(ControllerCredentials.isValid("ctl_bad", token))
        assertFalse(ControllerCredentials.isValid(ctlId, "rdt_tooShort"))
        val ex = assertThrows(ProtocolException::class.java) { ControllerCredentials("bad", token).validate() }
        assertEquals(ErrorCode.INTERNAL, ex.code)
        assertThrows(ProtocolException::class.java) { ControllerCredentials(ctlId, "bad").validate() }
    }

    @Test
    fun messageBuildersProduceExpectedEnvelopes() {
        val hello = ControllerMessages.hello(ctlId, token, "My Phone", ControllerPlatform.ANDROID, version = "1.0.0")
        assertEquals("hello", hello.type)
        assertEquals("android", hello.payload.obj("client")!!.string("platform"))
        assertEquals("1.0.0", hello.payload.obj("client")!!.string("version"))

        val req = ControllerMessages.sessionRequest(hostId, Preset.LOW, "c-1")
        assertEquals("session.request", req.type)
        assertEquals("c-1", req.id)
        assertEquals("low", req.payload.obj("stream")!!.string("preset"))

        val close = ControllerMessages.sessionClose(sid, "user_closed")
        assertEquals("session.close", close.type)
        assertEquals(sid, close.sessionId)
        assertEquals("user_closed", close.payload.string("reason"))

        val input = ControllerMessages.input(sid, "in-1", InputAction.PointerClick(0.25, 0.75))
        assertEquals("input", input.type)
        assertEquals(sid, input.sessionId)
        assertEquals("in-1", input.id)
        assertEquals("pointer.click", input.payload.obj("action")!!.string("kind"))

        val cfg = ControllerMessages.streamConfigure(
            sid, "c-2", preset = null, fps = 0, longEdge = 0, quality = 0, maxBitrateKbps = -5,
        )
        assertEquals(StreamSpec.FPS_MIN, cfg.payload.int("fps"))
        assertEquals(StreamSpec.LONG_EDGE_MIN, cfg.payload.int("long_edge"))
        assertEquals(StreamSpec.QUALITY_MIN, cfg.payload.int("quality"))
        assertEquals(StreamSpec.MAX_BITRATE_KBPS_MIN, cfg.payload.int("max_bitrate_kbps"))
        assertThrows(IllegalArgumentException::class.java) {
            ControllerMessages.streamConfigure(sid, "c-3")
        }
    }

    @Test
    fun sessionOpenedParserReadsHostAndController() {
        val env = Envelope.parse(sessionOpened())
        val opened = SessionOpened.fromEnvelope(env)
        assertEquals(sid, opened.sessionId)
        assertEquals("Pixel 8", opened.hostName)
        assertEquals("android_phone", opened.hostPlatform)
        assertEquals("Test", opened.controllerName)
        assertEquals("android_tv", opened.controllerPlatform)
    }

    @Test
    fun framesDecodeHelperValidatesAndExtractsJpeg() {
        val jpeg = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 9, 8, 7, 6, 0xFF.toByte(), 0xD9.toByte())
        val raw = FrameCodec.build(seq = 7, captureTsMs = 1234, width = 800, height = 600, jpeg = jpeg)
        val frame = ControllerFrames.decode(raw)
        assertEquals(7L, frame.seq)
        assertEquals(800, frame.width)
        assertEquals(600, frame.height)
        assertEquals(1234L, frame.header.captureTsMs)
        assertTrue(frame.isKeyframe)
        assertTrue(jpeg.contentEquals(frame.jpeg))
        assertNull(ControllerFrames.tryDecode(ByteArray(10)))
    }

    // ---- ControllerSessionBinder: token reuse / rebuild (API v1.7) ------------------------

    private fun host(id: String, name: String, online: Boolean, source: String = ControllerHosts.SOURCE_PAIRING) =
        ControllerHost(
            deviceId = id, name = name, platform = "android_phone",
            pairedAt = null, online = online, source = source,
        )

    @Test
    fun binderReusesValidTokenWhenListHostsSucceeds() {
        val existing = ControllerCredentials(ctlId, token)
        var created = 0
        val outcome = ControllerSessionBinder.bind(
            existing = existing,
            listHosts = { creds ->
                assertEquals(token, creds.controllerToken)
                listOf(
                    host("dev_bbbbbbbbbbbbbbbb", "Offline", online = false),
                    host("dev_aaaaaaaaaaaaaaaa", "Online", online = true, source = ControllerHosts.SOURCE_ACCOUNT),
                )
            },
            createSession = { _ -> created++; throw AssertionError("must not recreate") },
        )
        assertTrue(outcome is ControllerSessionBinder.Outcome.Reused)
        assertEquals(0, created)
        assertEquals(listOf("dev_aaaaaaaaaaaaaaaa", "dev_bbbbbbbbbbbbbbbb"), outcome.hosts.map { it.deviceId })
        assertEquals(existing, outcome.credentials)
    }

    @Test
    fun binderCreatesSessionWhenTokenMissing() {
        val fresh = ControllerCredentials(ctlId, token)
        var createCalls = 0
        val outcome = ControllerSessionBinder.bind(
            existing = null,
            listHosts = { creds ->
                assertEquals(fresh, creds)
                listOf(host(hostId, "Same account", online = true, source = ControllerHosts.SOURCE_ACCOUNT))
            },
            createSession = { _ -> createCalls++; fresh },
        )
        assertTrue(outcome is ControllerSessionBinder.Outcome.Created)
        assertEquals(1, createCalls)
        assertEquals(fresh, outcome.credentials)
        assertEquals(1, outcome.hosts.size)
    }

    @Test
    fun binderRecreatesOn401Or403FromListHosts() {
        for (code in listOf(ErrorCode.AUTH_REQUIRED, ErrorCode.AUTH_FAILED, ErrorCode.FORBIDDEN)) {
            val existing = ControllerCredentials(ctlId, token)
            val fresh = ControllerCredentials("ctl_fedcba9876543210", "rdt_" + "Z".repeat(43))
            var createCalls = 0
            var seenPrev: ControllerCredentials? = null
            val outcome = ControllerSessionBinder.bind(
                existing = existing,
                listHosts = { creds ->
                    if (creds == existing) throw ProtocolException(code, "rejected")
                    listOf(host(hostId, "After rebuild", online = true))
                },
                createSession = { prev -> createCalls++; seenPrev = prev; fresh },
            )
            assertTrue(outcome is ControllerSessionBinder.Outcome.Created)
            assertEquals(1, createCalls)
            assertEquals(
                "relay receives the previous generated controller id so the same controller is rotated",
                ctlId,
                seenPrev?.controllerId,
            )
            assertEquals(fresh, outcome.credentials)
        }
    }

    @Test
    fun binderPropagatesNonAuthErrors() {
        val existing = ControllerCredentials(ctlId, token)
        var createCalls = 0
        val ex = assertThrows(ProtocolException::class.java) {
            ControllerSessionBinder.bind(
                existing = existing,
                listHosts = { throw ProtocolException(ErrorCode.INTERNAL, "boom") },
                createSession = { _ -> createCalls++; existing },
            )
        }
        assertEquals(ErrorCode.INTERNAL, ex.code)
        assertEquals(0, createCalls)
    }

    @Test
    fun binderRecreatesWhenStoredCredentialsAreMalformed() {
        val fresh = ControllerCredentials(ctlId, token)
        var createCalls = 0
        val outcome = ControllerSessionBinder.bind(
            existing = ControllerCredentials("ctl_bad", "rdt_short"),
            listHosts = { listOf(host(hostId, "Fresh", online = true)) },
            createSession = { prev ->
                assertEquals("ctl_bad", prev?.controllerId)
                createCalls++; fresh
            },
        )
        assertTrue(outcome is ControllerSessionBinder.Outcome.Created)
        assertEquals(1, createCalls)
    }
}
