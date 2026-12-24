package com.remotedesktop.core.pairing

import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.JsonParser
import com.remotedesktop.core.protocol.JsonValue
import com.remotedesktop.core.protocol.Protocol
import com.remotedesktop.core.protocol.ProtocolException
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.HttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.io.IOException
import java.util.concurrent.TimeUnit

/** Result of `POST /api/v1/devices/register` and `POST /api/v1/devices/token/rotate`. */
data class RegisterResult(
    val deviceId: String,
    val deviceToken: String,
    val proto: Int = Protocol.VERSION,
    val serverTime: Long = 0,
)

/** Result of `POST /api/v1/pairing/codes` (PROTOCOL §4.4). */
data class PairingCode(
    val code: String,
    val expiresAt: Long,
    val ttlS: Int,
)

/** One paired controller as listed by `GET /api/v1/host/pairings` (PROTOCOL §4.6). */
data class PairedController(
    val controllerId: String,
    val name: String,
    val platform: String,
    val pairedAt: Long,
    val online: Boolean,
)

/** `GET /healthz` result (PROTOCOL §4.1). */
data class RelayHealth(
    val status: String,
    val proto: Int,
    val time: Long,
    val devicesOnline: Int,
)

/** Network-level failure (DNS, connect/read timeout, TLS) — the relay was never reached. */
class RelayTransportException(message: String, cause: Throwable? = null) : Exception(message, cause)

/**
 * Blocking REST client for the Android host agent (`/api/v1`, PROTOCOL §4).
 *
 * Only synchronous calls are exposed; Android callers invoke them on an IO dispatcher. Every
 * non-2xx response is converted to [ProtocolException] carrying the wire [ErrorCode] from the
 * `{"error":{"code","message","retryable"}}` body (PROTOCOL §2.4). Network failures raise
 * [RelayTransportException]. Tokens travel only in the `Authorization` header.
 */
class RelayRestClient(
    baseUrl: String = DEFAULT_BASE_URL,
    token: String? = null,
    private val enrollSecret: String? = null,
    private val http: OkHttpClient = defaultHttp(),
) {
    private val base: String = baseUrl.trimEnd('/')

    /** Host token (`rdt_...`). Updated after [rotateToken] or a new [register]. */
    @Volatile
    var token: String? = token

    // ---- §4.1 healthz --------------------------------------------------------------------

    fun health(): RelayHealth {
        val obj = parseObject(execute("GET", "/healthz", null, authenticated = false))
        return RelayHealth(
            status = obj.string("status") ?: "unknown",
            proto = obj.int("proto") ?: 0,
            time = obj.long("time") ?: 0,
            devicesOnline = obj.int("devices_online") ?: 0,
        )
    }

    // ---- §4.2 register -------------------------------------------------------------------

    /**
     * Registers this host as a NEW device. Each call creates a new device on the relay, so the
     * agent MUST persist the returned token and reuse it (see `HostAgent.ensureCredentials`).
     * Sends `X-Enroll-Secret` only when [enrollSecret] was configured.
     */
    fun register(
        name: String,
        platform: HostPlatform,
        clientVersion: String? = null,
        accountToken: String? = null,
    ): RegisterResult {
        val body = LinkedHashMap<String, JsonValue>()
        body["name"] = Json.str(name)
        body["platform"] = Json.str(platform.wire)
        if (clientVersion != null) body["client_version"] = Json.str(clientVersion)
        val json = com.remotedesktop.core.protocol.JsonWriter.write(JsonValue.Obj(body))
        val obj = parseObject(
            execute(
                "POST",
                "/api/v1/devices/register",
                json,
                authenticated = false,
                enroll = true,
                accountToken = accountToken,
            ),
        )
        return parseCredentials(obj, requireServerTime = true)
    }

    // ---- §4.3 token rotate ---------------------------------------------------------------

    fun rotateToken(): RegisterResult {
        val obj = parseObject(execute("POST", "/api/v1/devices/token/rotate", "{}", authenticated = true))
        val result = parseCredentials(obj, requireServerTime = false)
        token = result.deviceToken
        return result
    }

    // ---- §4.4 pairing codes --------------------------------------------------------------

    fun createPairingCode(): PairingCode {
        val obj = parseObject(execute("POST", "/api/v1/pairing/codes", "{}", authenticated = true))
        val code = obj.string("code") ?: throw ProtocolException(ErrorCode.INTERNAL, "pairing/codes response missing 'code'")
        if (!Protocol.PAIR_CODE_REGEX.matches(code)) {
            throw ProtocolException(ErrorCode.INTERNAL, "pairing/codes returned malformed code")
        }
        return PairingCode(
            code = code,
            expiresAt = obj.long("expires_at") ?: throw ProtocolException(ErrorCode.INTERNAL, "missing 'expires_at'"),
            ttlS = obj.int("ttl_s") ?: 0,
        )
    }

    // ---- §4.6 host pairing management ----------------------------------------------------

    fun listHostPairings(): List<PairedController> {
        val obj = parseObject(execute("GET", "/api/v1/host/pairings", null, authenticated = true))
        val arr = obj.arr("controllers") ?: return emptyList()
        return arr.items.map { item ->
            val o = item as? JsonValue.Obj ?: throw ProtocolException(ErrorCode.INTERNAL, "pairing entry is not an object")
            PairedController(
                controllerId = o.string("controller_id") ?: "",
                name = o.string("name") ?: "",
                platform = o.string("platform") ?: "",
                pairedAt = o.long("paired_at") ?: 0,
                online = o.bool("online") ?: false,
            )
        }
    }

    /** Revokes one controller's pairing. Returns true on `204`, false if `404 NOT_FOUND`. */
    fun revokePairing(controllerId: String): Boolean {
        try {
            execute("DELETE", "/api/v1/host/pairings/$controllerId", null, authenticated = true)
            return true
        } catch (e: ProtocolException) {
            if (e.code == ErrorCode.NOT_FOUND) return false
            throw e
        }
    }

    // ---- WebSocket URL -------------------------------------------------------------------

    /** `http(s)://host` → `ws(s)://host/ws` (no token in query — PROTOCOL §2.2). */
    fun wsUrl(): String {
        val url = base.toHttpUrl()
        // OkHttp's HttpUrl only accepts http/https schemes, so assemble ws/wss as text.
        val scheme = if (url.isHttps) "wss" else "ws"
        val defaultPort = HttpUrl.defaultPort(url.scheme)
        val portPart = if (url.port == defaultPort) "" else ":${url.port}"
        return "$scheme://${url.host}$portPart${Protocol.WS_PATH}"
    }

    // ---- internals -----------------------------------------------------------------------

    private fun parseCredentials(obj: JsonValue.Obj, requireServerTime: Boolean): RegisterResult {
        val deviceId = obj.string("device_id")
            ?: throw ProtocolException(ErrorCode.INTERNAL, "credentials response missing 'device_id'")
        val deviceToken = obj.string("device_token")
            ?: throw ProtocolException(ErrorCode.INTERNAL, "credentials response missing 'device_token'")
        if (!Protocol.DEVICE_ID_REGEX.matches(deviceId)) {
            throw ProtocolException(ErrorCode.INTERNAL, "malformed device_id")
        }
        if (!Protocol.TOKEN_REGEX.matches(deviceToken)) {
            throw ProtocolException(ErrorCode.INTERNAL, "malformed device_token")
        }
        val proto = obj.int("proto") ?: Protocol.VERSION
        if (proto != Protocol.VERSION) throw ProtocolException(ErrorCode.UNSUPPORTED_VERSION, "relay proto $proto")
        val serverTime = if (requireServerTime) {
            obj.long("server_time") ?: throw ProtocolException(ErrorCode.INTERNAL, "missing 'server_time'")
        } else {
            obj.long("server_time") ?: 0
        }
        return RegisterResult(deviceId, deviceToken, proto, serverTime)
    }

    private fun execute(
        method: String,
        path: String,
        body: String?,
        authenticated: Boolean,
        enroll: Boolean = false,
        accountToken: String? = null,
    ): String {
        val builder = Request.Builder().url(base + path).header("Accept", "application/json")
        if (authenticated) {
            val t = token ?: throw ProtocolException(ErrorCode.AUTH_REQUIRED, "no host token")
            builder.header("Authorization", "Bearer $t")
        } else if (!accountToken.isNullOrBlank()) {
            builder.header("Authorization", "Bearer $accountToken")
        }
        if (enroll && !enrollSecret.isNullOrEmpty()) {
            builder.header(Protocol.ENROLL_SECRET_HEADER, enrollSecret)
        }
        when (method) {
            "GET" -> builder.get()
            "DELETE" -> builder.delete()
            else -> builder.method(method, (body ?: "{}").toByteArray(Charsets.UTF_8).toRequestBody(JSON_MEDIA))
        }
        val response = try {
            http.newCall(builder.build()).execute()
        } catch (e: IOException) {
            throw RelayTransportException("relay unreachable: ${e.javaClass.simpleName}: ${e.message}", e)
        }
        response.use { resp ->
            val text = resp.body?.string() ?: ""
            if (resp.isSuccessful) return text
            throw toProtocolException(resp.code, text)
        }
    }

    companion object {
        /**
         * Default relay port (project convention: avoid common ports such as 8080/8787).
         * Always overridable through [baseUrl] / the phone Agent settings.
         */
        const val DEFAULT_RELAY_PORT: Int = 27183

        /** Default local relay base URL used by the Android phone agent (debug / `adb reverse`). */
        const val DEFAULT_BASE_URL: String = "http://127.0.0.1:$DEFAULT_RELAY_PORT"

        private val JSON_MEDIA = "application/json; charset=utf-8".toMediaType()

        fun defaultHttp(): OkHttpClient = OkHttpClient.Builder()
            .connectTimeout(10, TimeUnit.SECONDS)
            .readTimeout(15, TimeUnit.SECONDS)
            .writeTimeout(15, TimeUnit.SECONDS)
            .retryOnConnectionFailure(true)
            .build()

        private fun parseObject(text: String): JsonValue.Obj {
            val v = try {
                JsonParser.parse(text)
            } catch (e: Exception) {
                throw ProtocolException(ErrorCode.INTERNAL, "malformed JSON from relay")
            }
            return v as? JsonValue.Obj ?: throw ProtocolException(ErrorCode.INTERNAL, "relay response is not a JSON object")
        }

        /** Maps a REST error body (`{"error":{"code","message"}}`) to [ProtocolException]. */
        fun toProtocolException(status: Int, body: String): ProtocolException {
            val obj = runCatching { parseObject(body) }.getOrNull()
            val err = obj?.obj("error")
            val wire = err?.string("code")
            val code = (wire?.let { ErrorCode.fromWire(it) }) ?: when (status) {
                400 -> ErrorCode.INVALID_REQUEST
                401 -> ErrorCode.AUTH_FAILED
                403 -> ErrorCode.FORBIDDEN
                404 -> ErrorCode.NOT_FOUND
                409 -> ErrorCode.SESSION_BUSY
                413 -> ErrorCode.PAYLOAD_TOO_LARGE
                429 -> ErrorCode.RATE_LIMITED
                else -> ErrorCode.INTERNAL
            }
            val message = err?.string("message") ?: "relay HTTP $status"
            return ProtocolException(code, message)
        }
    }
}
