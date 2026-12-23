package com.remotedesktop.core.ws

import com.remotedesktop.core.protocol.CloseCode
import com.remotedesktop.core.protocol.Envelope
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FrameCodec
import com.remotedesktop.core.protocol.HelloOk
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.MessageType
import com.remotedesktop.core.protocol.Messages
import com.remotedesktop.core.protocol.Protocol
import com.remotedesktop.core.protocol.ProtocolException
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ProtocolClientTest {

    // ---- harness ---------------------------------------------------------------------

    private class RecordingListener : ProtocolClient.Listener {
        val ready = ArrayList<HelloOk.Limits>()
        val envelopes = ArrayList<Envelope>()
        val frames = ArrayList<ByteArray>()
        val pongs = ArrayList<Long>()
        val errors = ArrayList<Pair<ProtocolException, Boolean>>()
        val disconnects = ArrayList<Triple<Int?, String, Boolean>>()

        override fun onReady(limits: HelloOk.Limits) { ready += limits }
        override fun onEnvelope(env: Envelope) { envelopes += env }
        override fun onFrame(frame: ByteArray) { frames += frame }
        override fun onPong(rttMs: Long) { pongs += rttMs }
        override fun onProtocolError(error: ProtocolException, fatal: Boolean) { errors += error to fatal }
        override fun onDisconnected(code: Int?, reason: String, willReconnect: Boolean) { disconnects += Triple(code, reason, willReconnect) }
    }

    private class Harness(jitter: () -> Double = { 1.0 }) {
        val scheduler = ManualScheduler(1_000L)
        val transports = ArrayList<FakeTransport>()
        val listener = RecordingListener()
        val client = ProtocolClient(
            transportFactory = { FakeTransport().also { transports += it } },
            listener = listener,
            scheduler = scheduler,
            clock = { scheduler.now },
            jitter = jitter,
        )

        fun open(): FakeTransport {
            client.connect(CONFIG)
            return transports.last()
        }

        fun handshake(helloOk: String = helloOkJson()): FakeTransport {
            val t = open()
            t.receiveText(helloOk)
            return t
        }

        fun lastSent(): Envelope = Envelope.parse(transports.last().sentTexts.last())
    }

    private companion object {
        const val DEVICE_ID = "dev_0123456789abcdef"
        const val TOKEN = "rdt_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        const val URL = "ws://relay.test:27183/ws"

        val CONFIG = ProtocolClient.Config(
            url = URL,
            deviceId = DEVICE_ID,
            token = TOKEN,
            clientName = "android-phone-test",
            platform = HostPlatform.ANDROID_PHONE,
            version = "0.1.0",
        )

        fun helloOkJson(
            proto: Int = Protocol.VERSION,
            heartbeatIntervalMs: Long = 10_000L,
            heartbeatTimeoutMs: Long = 30_000L,
        ): String = Envelope(
            MessageType.HELLO_OK,
            payload = Json.obj(
                "proto" to Json.num(proto),
                "role" to Json.str("host"),
                "device_id" to Json.str(DEVICE_ID),
                "server_time" to Json.num(1_000L),
                "limits" to Json.obj(
                    "hello_timeout_ms" to Json.num(5_000L),
                    "heartbeat_interval_ms" to Json.num(heartbeatIntervalMs),
                    "heartbeat_timeout_ms" to Json.num(heartbeatTimeoutMs),
                    "invite_timeout_ms" to Json.num(30_000L),
                    "max_control_bytes" to Json.num(Protocol.MAX_CONTROL_BYTES),
                    "max_frame_bytes" to Json.num(524_288L),
                    "max_input_msg_per_sec" to Json.num(60L),
                ),
            ),
        ).encode()
    }

    // ---- handshake -------------------------------------------------------------------

    @Test
    fun handshakeSendsHelloAndBecomesReady() {
        val h = Harness()
        val t = h.open()

        assertEquals(URL, t.connectedUrl)
        assertEquals(ProtocolClient.State.HANDSHAKING, h.client.state)
        assertEquals(1, t.sentTexts.size)

        val hello = Envelope.parse(t.sentTexts.single())
        assertEquals(MessageType.HELLO, hello.type)
        assertEquals(Protocol.VERSION.toLong(), hello.payload.long("proto"))
        assertEquals("host", hello.payload.string("role"))
        assertEquals(DEVICE_ID, hello.payload.string("device_id"))
        assertEquals(TOKEN, hello.payload.string("token"))
        val clientInfo = hello.payload.obj("client")
        assertNotNull(clientInfo)
        assertEquals("android-phone-test", clientInfo!!.string("name"))
        assertEquals("android_phone", clientInfo.string("platform"))
        assertEquals("0.1.0", clientInfo.string("version"))

        t.receiveText(helloOkJson())

        assertEquals(ProtocolClient.State.READY, h.client.state)
        assertTrue(h.client.isReady)
        assertEquals(1, h.listener.ready.size)
        assertEquals(10_000L, h.listener.ready.single().heartbeatIntervalMs)
        assertEquals(30_000L, h.listener.ready.single().heartbeatTimeoutMs)
    }

    @Test
    fun messageBeforeHelloOkIsRejectedButHandshakeCanStillFinish() {
        val h = Harness()
        val t = h.open()
        t.receiveText(Messages.ping(1L).encode())

        assertEquals(ProtocolClient.State.HANDSHAKING, h.client.state)
        assertEquals(1, h.listener.errors.size)
        assertEquals(ErrorCode.INVALID_REQUEST, h.listener.errors.single().first.code)
        assertFalse(h.listener.errors.single().second)

        t.receiveText(helloOkJson())
        assertEquals(ProtocolClient.State.READY, h.client.state)
    }

    @Test
    fun helloOkWithWrongProtoIsFatal() {
        val h = Harness()
        val t = h.open()
        t.receiveText(helloOkJson(proto = 2))

        assertEquals(ProtocolClient.State.CLOSED, h.client.state)
        assertEquals(1, h.listener.errors.size)
        assertEquals(ErrorCode.UNSUPPORTED_VERSION, h.listener.errors.single().first.code)
        assertTrue(h.listener.errors.single().second)
        assertEquals(CloseCode.UNSUPPORTED_VERSION, t.closedWith?.first)
        assertTrue(h.listener.disconnects.any { !it.third })

        h.scheduler.advance(60_000)
        assertEquals(1, h.transports.size)
    }

    @Test
    fun helloTimeoutTriggersReconnect() {
        val h = Harness()
        val t = h.open()

        h.scheduler.advance(4_999)
        assertEquals(ProtocolClient.State.HANDSHAKING, h.client.state)
        assertEquals(1, h.transports.size)

        h.scheduler.advance(1)
        assertEquals(ProtocolClient.State.RECONNECT_WAIT, h.client.state)
        assertTrue(t.cancelled)
        assertTrue(h.listener.disconnects.any { it.second == "hello timeout" && it.third })

        h.scheduler.advance(500)
        assertEquals(2, h.transports.size)
        assertEquals(ProtocolClient.State.HANDSHAKING, h.client.state)
    }

    // ---- heartbeat -------------------------------------------------------------------

    @Test
    fun pingIsSentAfterHeartbeatIntervalAndPongReportsRtt() {
        val h = Harness()
        val t = h.handshake()
        assertEquals(1, t.sentTexts.size)

        h.scheduler.advance(9_999)
        assertEquals("no ping before heartbeat_interval_ms", 1, t.sentTexts.size)

        h.scheduler.advance(1)
        assertEquals(2, t.sentTexts.size)
        val ping = Envelope.parse(t.sentTexts.last())
        assertEquals(MessageType.PING, ping.type)
        assertEquals(11_000L, ping.payload.long("echo"))

        h.scheduler.advance(500) // now = 11_500
        t.receiveText(Envelope(MessageType.PONG, payload = Json.obj("echo" to Json.num(11_000L))).encode())
        assertEquals(listOf(500L), h.listener.pongs)
    }

    @Test
    fun heartbeatIntervalIsClampedToFiveThroughFifteenSeconds() {
        // heartbeat_interval_ms=2000 must be raised to 5000 ms.
        val fast = Harness()
        val t1 = fast.handshake(helloOkJson(heartbeatIntervalMs = 2_000L, heartbeatTimeoutMs = 30_000L))
        fast.scheduler.advance(4_999)
        assertEquals(1, t1.sentTexts.size)
        fast.scheduler.advance(1)
        assertEquals(2, t1.sentTexts.size)
        assertEquals(MessageType.PING, Envelope.parse(t1.sentTexts.last()).type)

        // heartbeat_interval_ms=60_000 must be lowered to 15_000 ms.
        val slow = Harness()
        val t2 = slow.handshake(helloOkJson(heartbeatIntervalMs = 60_000L, heartbeatTimeoutMs = 30_000L))
        slow.scheduler.advance(14_999)
        assertEquals(1, t2.sentTexts.size)
        slow.scheduler.advance(1)
        assertEquals(2, t2.sentTexts.size)
        assertEquals(MessageType.PING, Envelope.parse(t2.sentTexts.last()).type)
    }

    @Test
    fun unansweredPingForcesReconnect() {
        val h = Harness()
        val t = h.handshake()

        h.scheduler.advance(10_000) // ping sent at 11_000
        assertEquals(MessageType.PING, Envelope.parse(t.sentTexts.last()).type)

        h.scheduler.advance(30_000) // to 41_000: exactly at timeout, still waiting
        assertEquals(ProtocolClient.State.READY, h.client.state)

        h.scheduler.advance(1_000) // to 42_000: 31_000 ms unanswered → reconnect
        assertEquals(ProtocolClient.State.RECONNECT_WAIT, h.client.state)
        assertTrue(t.cancelled)
        assertTrue(h.listener.disconnects.any { it.second == "heartbeat timeout" && it.third })

        h.scheduler.advance(500)
        assertEquals(2, h.transports.size)
        assertEquals(ProtocolClient.State.HANDSHAKING, h.client.state)
        assertEquals(MessageType.HELLO, Envelope.parse(h.transports.last().sentTexts.single()).type)
    }

    @Test
    fun serverPingIsAnsweredWithPongEchoingId() {
        val h = Harness()
        val t = h.handshake()

        t.receiveText(Messages.ping(777L, id = "p-9").encode())

        val pong = Envelope.parse(t.sentTexts.last())
        assertEquals(MessageType.PONG, pong.type)
        assertEquals("p-9", pong.id)
        assertEquals(777L, pong.payload.long("echo"))
    }

    // ---- close handling & backoff ----------------------------------------------------

    @Test
    fun fatalCloseCodeStopsClientWithoutReconnect() {
        val h = Harness()
        val t = h.handshake()

        t.serverClose(CloseCode.AUTH_FAILED, "bad token")

        assertEquals(ProtocolClient.State.CLOSED, h.client.state)
        assertEquals(1, h.listener.errors.size)
        assertEquals(ErrorCode.AUTH_FAILED, h.listener.errors.single().first.code)
        assertTrue(h.listener.errors.single().second)
        assertEquals(Triple<Int?, String, Boolean>(CloseCode.AUTH_FAILED, "bad token", false), h.listener.disconnects.last())

        h.scheduler.advance(120_000)
        assertEquals("no reconnect after a non-retryable close", 1, h.transports.size)
    }

    @Test
    fun retryableCloseReconnectsWithBackoff() {
        val h = Harness()
        val t = h.handshake()

        t.serverClose(CloseCode.HOST_OFFLINE, "relay restart")
        assertEquals(ProtocolClient.State.RECONNECT_WAIT, h.client.state)
        assertTrue(h.listener.disconnects.any { it.first == CloseCode.HOST_OFFLINE && it.third })

        h.scheduler.advance(499)
        assertEquals(1, h.transports.size)
        h.scheduler.advance(1)
        assertEquals(2, h.transports.size)
        assertEquals(ProtocolClient.State.HANDSHAKING, h.client.state)

        // Second failure: delay doubles to 1000 ms.
        h.transports.last().serverClose(CloseCode.SHUTDOWN, "")
        h.scheduler.advance(999)
        assertEquals(2, h.transports.size)
        h.scheduler.advance(1)
        assertEquals(3, h.transports.size)
    }

    @Test
    fun backoffDelayIsCappedAtTenSeconds() {
        val h = Harness()
        val expected = listOf(500L, 1_000L, 2_000L, 4_000L, 8_000L, 10_000L, 10_000L, 10_000L)
        expected.forEachIndexed { i, ms ->
            assertEquals("attempt $i", ms, h.client.backoffDelay(i))
        }
    }

    @Test
    fun jitterScalesBackoffWithinTwentyPercent() {
        val low = Harness(jitter = { 0.8 }).client.backoffDelay(0)
        val high = Harness(jitter = { 1.2 }).client.backoffDelay(0)
        assertEquals(400L, low)
        assertEquals(600L, high)
    }

    @Test
    fun explicitCloseStopsReconnectAndIsIdempotent() {
        val h = Harness()
        val t = h.handshake()

        h.client.close("bye")

        assertEquals(ProtocolClient.State.CLOSED, h.client.state)
        assertEquals(CloseCode.NORMAL to "bye", t.closedWith)
        assertEquals(Triple<Int?, String, Boolean>(CloseCode.NORMAL, "bye", false), h.listener.disconnects.last())

        h.client.close("again")
        h.scheduler.advance(60_000)
        assertEquals(1, h.transports.size)
        assertEquals(2, h.listener.disconnects.size)
    }

    // ---- payload validation ----------------------------------------------------------

    @Test
    fun malformedJsonReportsNonFatalErrorAndKeepsConnection() {
        val h = Harness()
        val t = h.handshake()

        t.receiveText("{not valid json")

        assertEquals(ProtocolClient.State.READY, h.client.state)
        assertEquals(1, h.listener.errors.size)
        assertEquals(ErrorCode.INVALID_REQUEST, h.listener.errors.single().first.code)
        assertFalse(h.listener.errors.single().second)

        assertTrue(h.client.send(Messages.ping(5L)))
    }

    @Test
    fun envelopeWithoutTypeIsRejected() {
        val h = Harness()
        val t = h.handshake()

        t.receiveText("""{"id":"x","payload":{}}""")

        assertEquals(ErrorCode.INVALID_REQUEST, h.listener.errors.single().first.code)
        assertEquals(ProtocolClient.State.READY, h.client.state)
    }

    @Test
    fun invalidBinaryFrameIsRejectedAndValidFrameIsForwarded() {
        val h = Harness()
        val t = h.handshake()

        t.receiveBinary(byteArrayOf(1, 2, 3, 4))
        assertEquals(ErrorCode.INVALID_FRAME, h.listener.errors.single().first.code)
        assertFalse(h.listener.errors.single().second)
        assertTrue(h.listener.frames.isEmpty())
        assertEquals(ProtocolClient.State.READY, h.client.state)

        t.receiveBinary(FrameCodec.GOLDEN_FRAME)
        assertEquals(1, h.listener.frames.size)
        assertArrayEquals(FrameCodec.GOLDEN_FRAME, h.listener.frames.single())
    }

    @Test
    fun sendRequiresReadyState() {
        val h = Harness()
        assertFalse(h.client.send(Messages.ping(1L)))

        val t = h.handshake()
        assertTrue(h.client.send(Messages.ping(2L)))
        assertTrue(h.client.sendFrame(FrameCodec.GOLDEN_FRAME))
        assertEquals(FrameCodec.GOLDEN_FRAME.size, t.sentBinary.single().size)

        h.client.close()
        assertFalse(h.client.send(Messages.ping(3L)))
        assertFalse(h.client.sendFrame(FrameCodec.GOLDEN_FRAME))
    }

    @Test
    fun postHandshakeEnvelopesAreForwardedToListener() {
        val h = Harness()
        val t = h.handshake()

        val invite = Envelope(
            MessageType.SESSION_INVITE,
            sessionId = "s-1",
            payload = Json.obj(
                "controller" to Json.obj(
                    "controller_id" to Json.str("ctl_0123456789abcdef"),
                    "name" to Json.str("iphone"),
                    "platform" to Json.str("ios"),
                ),
                "requested" to Json.obj("preset" to Json.str("balanced")),
            ),
        )
        t.receiveText(invite.encode())

        assertEquals(1, h.listener.envelopes.size)
        assertEquals(MessageType.SESSION_INVITE, h.listener.envelopes.single().type)
        assertEquals("s-1", h.listener.envelopes.single().sessionId)
    }

    @Test
    fun errorEnvelopeAfterHandshakeIsReportedAsNonFatal() {
        val h = Harness()
        val t = h.handshake()

        t.receiveText(Messages.error(ErrorCode.RATE_LIMITED, "slow down", ref = "h-7").encode())

        assertEquals(1, h.listener.errors.size)
        assertEquals(ErrorCode.RATE_LIMITED, h.listener.errors.single().first.code)
        assertEquals("h-7", h.listener.errors.single().first.ref)
        assertFalse(h.listener.errors.single().second)
        assertEquals(ProtocolClient.State.READY, h.client.state)
        assertTrue(h.listener.envelopes.isEmpty())
    }

    @Test
    fun transportFailureSchedulesReconnect() {
        val h = Harness()
        val t = h.handshake()

        t.fail(RuntimeException("socket reset"))

        assertEquals(ProtocolClient.State.RECONNECT_WAIT, h.client.state)
        assertTrue(h.listener.disconnects.any { it.second.contains("socket reset") && it.third })

        h.scheduler.advance(500)
        assertEquals(2, h.transports.size)
    }
}
