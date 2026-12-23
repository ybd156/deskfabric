package com.remotedesktop.core.pairing

import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.JsonParser
import com.remotedesktop.core.protocol.JsonValue
import com.remotedesktop.core.protocol.ProtocolException
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket

class RelayRestClientTest {

    // ---- stub relay --------------------------------------------------------------------

    private class StubRelay : AutoCloseable {
        data class Req(
            val method: String,
            val path: String,
            val query: String?,
            val auth: String?,
            val enroll: String?,
            val contentType: String?,
            val body: String,
        )

        val requests = ArrayList<Req>()

        @Volatile
        private var responder: (Req) -> Pair<Int, String> = { 404 to "" }

        // Minimal HTTP/1.1 stub on a raw ServerSocket: the android.jar test classpath does not
        // expose jdk.httpserver (com.sun.net.httpserver), and one request per connection is
        // all the client needs (we always answer with Connection: close).
        private val server = ServerSocket(0, 50, InetAddress.getByName("127.0.0.1"))

        val baseUrl: String get() = "http://127.0.0.1:${server.localPort}"

        init {
            Thread({ acceptLoop() }, "stub-relay").apply { isDaemon = true }.start()
        }

        private fun acceptLoop() {
            while (!server.isClosed) {
                val socket = try {
                    server.accept()
                } catch (e: IOException) {
                    return
                }
                try {
                    socket.use { handle(it) }
                } catch (e: IOException) {
                    // The client went away; keep serving the next connection.
                }
            }
        }

        private fun handle(socket: Socket) {
            val input = socket.getInputStream().buffered()
            val requestLine = readLine(input) ?: return
            val parts = requestLine.split(" ")
            val method = parts.getOrElse(0) { "" }
            val target = parts.getOrElse(1) { "/" }
            val headers = LinkedHashMap<String, String>()
            while (true) {
                val line = readLine(input) ?: break
                if (line.isEmpty()) break
                val idx = line.indexOf(':')
                if (idx > 0) headers[line.substring(0, idx).trim().lowercase()] = line.substring(idx + 1).trim()
            }
            val contentLength = headers["content-length"]?.toIntOrNull() ?: 0
            val bodyBytes = ByteArray(contentLength)
            var read = 0
            while (read < contentLength) {
                val n = input.read(bodyBytes, read, contentLength - read)
                if (n < 0) break
                read += n
            }
            val body = String(bodyBytes, 0, read, Charsets.UTF_8)
            val q = target.indexOf('?')
            val path = if (q < 0) target else target.substring(0, q)
            val query = if (q < 0) null else target.substring(q + 1)
            val req = Req(
                method = method,
                path = path,
                query = query,
                auth = headers["authorization"],
                enroll = headers["x-enroll-secret"],
                contentType = headers["content-type"],
                body = body,
            )
            synchronized(requests) { requests += req }
            val (status, resp) = responder(req)
            val bytes = resp.toByteArray(Charsets.UTF_8)
            val reason = when (status) {
                200 -> "OK"
                201 -> "Created"
                204 -> "No Content"
                400 -> "Bad Request"
                401 -> "Unauthorized"
                404 -> "Not Found"
                409 -> "Conflict"
                500 -> "Internal Server Error"
                else -> "Status"
            }
            val out = socket.getOutputStream()
            val head = StringBuilder()
                .append("HTTP/1.1 ").append(status).append(' ').append(reason).append("\r\n")
            if (status != 204) {
                head.append("Content-Type: application/json\r\n")
                head.append("Content-Length: ").append(bytes.size).append("\r\n")
            }
            head.append("Connection: close\r\n\r\n")
            out.write(head.toString().toByteArray(Charsets.US_ASCII))
            if (status != 204 && bytes.isNotEmpty()) out.write(bytes)
            out.flush()
        }

        private fun readLine(input: InputStream): String? {
            val buf = ByteArrayOutputStream()
            while (true) {
                val b = input.read()
                if (b < 0) return if (buf.size() == 0) null else buf.toString("UTF-8")
                if (b == '\n'.code) {
                    val s = buf.toString("UTF-8")
                    return if (s.endsWith("\r")) s.dropLast(1) else s
                }
                buf.write(b)
            }
        }

        fun respond(status: Int, body: String) {
            responder = { status to body }
        }

        fun respondWith(fn: (Req) -> Pair<Int, String>) {
            responder = fn
        }

        fun last(): Req = synchronized(requests) { requests.last() }

        override fun close() {
            try {
                server.close()
            } catch (e: IOException) {
                // already closed
            }
        }
    }

    private lateinit var relay: StubRelay

    @Before
    fun setUp() {
        relay = StubRelay()
    }

    @After
    fun tearDown() {
        relay.close()
    }

    // ---- port convention -----------------------------------------------------------------

    @Test
    fun defaultRelayAddressUsesProjectPort27183() {
        assertEquals(27183, RelayRestClient.DEFAULT_RELAY_PORT)
        assertEquals("http://127.0.0.1:27183", RelayRestClient.DEFAULT_BASE_URL)

        // The default constructor argument must use the same address (no explicit baseUrl).
        val client = RelayRestClient(token = TOKEN)
        assertEquals("ws://127.0.0.1:27183/ws", client.wsUrl())
    }

    @Test
    fun baseUrlRemainsConfigurable() {
        val client = RelayRestClient("https://relay.example.com:9443/", token = TOKEN)
        assertEquals("wss://relay.example.com:9443/ws", client.wsUrl())
    }

    // ---- healthz -----------------------------------------------------------------------

    @Test
    fun healthParsesBodyAndSendsNoAuth() {
        relay.respond(200, """{"status":"ok","proto":1,"time":1700000000000,"devices_online":3}""")
        val client = RelayRestClient(relay.baseUrl)

        val health = client.health()

        assertEquals("ok", health.status)
        assertEquals(1, health.proto)
        assertEquals(1700000000000L, health.time)
        assertEquals(3, health.devicesOnline)
        val req = relay.last()
        assertEquals("GET", req.method)
        assertEquals("/healthz", req.path)
        assertNull(req.auth)
        assertNull(req.enroll)
    }

    @Test
    fun healthNon2xxWithoutErrorBodyMapsByStatus() {
        relay.respond(503, "upstream down")
        val client = RelayRestClient(relay.baseUrl)
        try {
            client.health()
            fail("expected ProtocolException")
        } catch (e: ProtocolException) {
            assertEquals(ErrorCode.INTERNAL, e.code)
        }
    }

    // ---- register ------------------------------------------------------------------------

    @Test
    fun registerSendsEnrollSecretAndParsesCredentials() {
        relay.respond(201, """{"device_id":"$DEVICE_ID","device_token":"$NEW_TOKEN","proto":1,"server_time":1700000000123}""")
        val client = RelayRestClient(relay.baseUrl, enrollSecret = "enroll-123")

        val result = client.register("Pixel 8", HostPlatform.ANDROID_PHONE, "0.1.0")

        assertEquals(DEVICE_ID, result.deviceId)
        assertEquals(NEW_TOKEN, result.deviceToken)
        assertEquals(1, result.proto)
        assertEquals(1700000000123L, result.serverTime)
        // register() must not silently install the token; the caller persists it and sets token.
        assertNull(client.token)

        val req = relay.last()
        assertEquals("POST", req.method)
        assertEquals("/api/v1/devices/register", req.path)
        assertEquals("enroll-123", req.enroll)
        assertNull(req.auth)
        assertTrue(req.contentType.orEmpty().startsWith("application/json"))

        val body = bodyObj(req)
        assertEquals("Pixel 8", body.string("name"))
        assertEquals("android_phone", body.string("platform"))
        assertEquals("0.1.0", body.string("client_version"))
    }

    @Test
    fun registerOmitsOptionalHeadersAndClientVersion() {
        relay.respond(201, """{"device_id":"$DEVICE_ID","device_token":"$NEW_TOKEN","proto":1,"server_time":1}""")
        val client = RelayRestClient(relay.baseUrl)

        client.register("Android phone", HostPlatform.ANDROID_PHONE)

        val req = relay.last()
        assertNull(req.enroll)
        assertNull(req.auth)
        assertFalse(bodyObj(req).has("client_version"))
    }

    @Test
    fun registerProtoMismatchIsUnsupportedVersion() {
        relay.respond(201, """{"device_id":"$DEVICE_ID","device_token":"$NEW_TOKEN","proto":2,"server_time":1}""")
        val client = RelayRestClient(relay.baseUrl)
        try {
            client.register("Pixel", HostPlatform.ANDROID_PHONE)
            fail("expected ProtocolException")
        } catch (e: ProtocolException) {
            assertEquals(ErrorCode.UNSUPPORTED_VERSION, e.code)
        }
    }

    @Test
    fun registerRejectsMalformedToken() {
        relay.respond(201, """{"device_id":"$DEVICE_ID","device_token":"not-a-token","proto":1,"server_time":1}""")
        val client = RelayRestClient(relay.baseUrl)
        try {
            client.register("Pixel", HostPlatform.ANDROID_PHONE)
            fail("expected ProtocolException")
        } catch (e: ProtocolException) {
            assertEquals(ErrorCode.INTERNAL, e.code)
        }
    }

    @Test
    fun registerErrorBodyMapsToWireCode() {
        relay.respond(400, """{"error":{"code":"INVALID_REQUEST","message":"name too long","retryable":false}}""")
        val client = RelayRestClient(relay.baseUrl)
        try {
            client.register("x".repeat(500), HostPlatform.ANDROID_PHONE)
            fail("expected ProtocolException")
        } catch (e: ProtocolException) {
            assertEquals(ErrorCode.INVALID_REQUEST, e.code)
            assertEquals("name too long", e.message)
        }
    }

    // ---- token rotate -------------------------------------------------------------------

    @Test
    fun rotateTokenSendsBearerAndInstallsNewToken() {
        relay.respond(200, """{"device_id":"$DEVICE_ID","device_token":"$NEW_TOKEN","proto":1}""")
        val client = RelayRestClient(relay.baseUrl, token = OLD_TOKEN)

        val result = client.rotateToken()

        assertEquals(NEW_TOKEN, result.deviceToken)
        assertEquals(NEW_TOKEN, client.token)
        val req = relay.last()
        assertEquals("POST", req.method)
        assertEquals("/api/v1/devices/token/rotate", req.path)
        assertEquals("Bearer $OLD_TOKEN", req.auth)
        assertEquals("{}", req.body)
    }

    @Test
    fun authenticatedCallWithoutTokenFailsBeforeAnyHttp() {
        val client = RelayRestClient(relay.baseUrl)
        try {
            client.rotateToken()
            fail("expected ProtocolException")
        } catch (e: ProtocolException) {
            assertEquals(ErrorCode.AUTH_REQUIRED, e.code)
        }
        assertTrue(relay.requests.isEmpty())
    }

    // ---- pairing codes ------------------------------------------------------------------

    @Test
    fun createPairingCodeParsesCode() {
        relay.respond(200, """{"code":"123456","expires_at":1700000300000,"ttl_s":300}""")
        val client = RelayRestClient(relay.baseUrl, token = OLD_TOKEN)

        val pc = client.createPairingCode()

        assertEquals("123456", pc.code)
        assertEquals(1700000300000L, pc.expiresAt)
        assertEquals(300, pc.ttlS)
        val req = relay.last()
        assertEquals("POST", req.method)
        assertEquals("/api/v1/pairing/codes", req.path)
        assertEquals("Bearer $OLD_TOKEN", req.auth)
    }

    @Test
    fun createPairingCodeRejectsMalformedCode() {
        relay.respond(200, """{"code":"12ab56","expires_at":1,"ttl_s":300}""")
        val client = RelayRestClient(relay.baseUrl, token = OLD_TOKEN)
        try {
            client.createPairingCode()
            fail("expected ProtocolException")
        } catch (e: ProtocolException) {
            assertEquals(ErrorCode.INTERNAL, e.code)
        }
    }

    @Test
    fun createPairingCodeAuthFailureMapsToAuthFailed() {
        relay.respond(401, """{"error":{"code":"AUTH_FAILED","message":"revoked token","retryable":false}}""")
        val client = RelayRestClient(relay.baseUrl, token = OLD_TOKEN)
        try {
            client.createPairingCode()
            fail("expected ProtocolException")
        } catch (e: ProtocolException) {
            assertEquals(ErrorCode.AUTH_FAILED, e.code)
            assertEquals("revoked token", e.message)
        }
    }

    // ---- host pairing management --------------------------------------------------------

    @Test
    fun listHostPairingsParsesControllers() {
        relay.respond(
            200,
            """{"controllers":[
                {"controller_id":"ctl_0123456789abcdef","name":"iPhone","platform":"ios","paired_at":1700000000000,"online":true},
                {"controller_id":"ctl_fedcba9876543210","name":"PC","platform":"windows","paired_at":1700000001000,"online":false}
            ]}""",
        )
        val client = RelayRestClient(relay.baseUrl, token = OLD_TOKEN)

        val list = client.listHostPairings()

        assertEquals(2, list.size)
        assertEquals("ctl_0123456789abcdef", list[0].controllerId)
        assertEquals("iPhone", list[0].name)
        assertEquals("ios", list[0].platform)
        assertEquals(1700000000000L, list[0].pairedAt)
        assertTrue(list[0].online)
        assertFalse(list[1].online)
        assertEquals("GET", relay.last().method)
        assertEquals("/api/v1/host/pairings", relay.last().path)
        assertEquals("Bearer $OLD_TOKEN", relay.last().auth)
    }

    @Test
    fun listHostPairingsWithoutControllersKeyIsEmpty() {
        relay.respond(200, """{}""")
        val client = RelayRestClient(relay.baseUrl, token = OLD_TOKEN)
        assertTrue(client.listHostPairings().isEmpty())
    }

    @Test
    fun revokePairingTrueOn204FalseOn404() {
        relay.respondWith { req ->
            when (req.path) {
                "/api/v1/host/pairings/ctl_0123456789abcdef" -> 204 to ""
                else -> 404 to """{"error":{"code":"NOT_FOUND","message":"unknown pairing"}}"""
            }
        }
        val client = RelayRestClient(relay.baseUrl, token = OLD_TOKEN)

        assertTrue(client.revokePairing("ctl_0123456789abcdef"))
        assertEquals("DELETE", relay.last().method)
        assertEquals("Bearer $OLD_TOKEN", relay.last().auth)

        assertFalse(client.revokePairing("ctl_fedcba9876543210"))
    }

    @Test
    fun revokePairingPropagatesOtherErrors() {
        relay.respond(500, """{"error":{"code":"INTERNAL","message":"db down"}}""")
        val client = RelayRestClient(relay.baseUrl, token = OLD_TOKEN)
        try {
            client.revokePairing("ctl_0123456789abcdef")
            fail("expected ProtocolException")
        } catch (e: ProtocolException) {
            assertEquals(ErrorCode.INTERNAL, e.code)
        }
    }

    // ---- ws url & transport failures ----------------------------------------------------

    @Test
    fun wsUrlDerivesFromBaseUrl() {
        assertEquals(
            "ws://10.0.0.5:27183/ws",
            RelayRestClient("http://10.0.0.5:27183").wsUrl(),
        )
        assertEquals(
            "wss://relay.example.com/ws",
            RelayRestClient("https://relay.example.com").wsUrl(),
        )
    }

    @Test
    fun unreachableRelayRaisesTransportException() {
        val port = ServerSocket(0).use { it.localPort }
        val client = RelayRestClient("http://127.0.0.1:$port")
        try {
            client.health()
            fail("expected RelayTransportException")
        } catch (e: RelayTransportException) {
            assertTrue(e.message.orEmpty().startsWith("relay unreachable"))
        }
    }

    // ---- status → error mapping ---------------------------------------------------------

    @Test
    fun toProtocolExceptionMapsStatusesWithoutBodyCode() {
        val expected = mapOf(
            400 to ErrorCode.INVALID_REQUEST,
            401 to ErrorCode.AUTH_FAILED,
            403 to ErrorCode.FORBIDDEN,
            404 to ErrorCode.NOT_FOUND,
            409 to ErrorCode.SESSION_BUSY,
            413 to ErrorCode.PAYLOAD_TOO_LARGE,
            429 to ErrorCode.RATE_LIMITED,
            500 to ErrorCode.INTERNAL,
            503 to ErrorCode.INTERNAL,
        )
        expected.forEach { (status, code) ->
            val e = RelayRestClient.toProtocolException(status, "not json")
            assertEquals("HTTP $status", code, e.code)
            assertEquals("relay HTTP $status", e.message)
        }
    }

    @Test
    fun toProtocolExceptionPrefersBodyErrorCode() {
        val e = RelayRestClient.toProtocolException(409, """{"error":{"code":"HOST_OFFLINE","message":"host offline"}}""")
        assertEquals(ErrorCode.HOST_OFFLINE, e.code)
        assertEquals("host offline", e.message)
    }

    // ---- helpers -----------------------------------------------------------------------

    private fun bodyObj(req: StubRelay.Req): JsonValue.Obj =
        JsonParser.parse(req.body) as JsonValue.Obj

    private companion object {
        const val DEVICE_ID = "dev_0123456789abcdef"
        const val TOKEN = "rdt_CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC"
        const val OLD_TOKEN = "rdt_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        const val NEW_TOKEN = "rdt_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"
    }
}
