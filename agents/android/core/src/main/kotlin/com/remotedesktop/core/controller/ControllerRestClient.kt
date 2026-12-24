package com.remotedesktop.core.controller

import com.remotedesktop.core.pairing.RelayRestClient
import com.remotedesktop.core.pairing.RelayTransportException
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.JsonParser
import com.remotedesktop.core.protocol.JsonValue
import com.remotedesktop.core.protocol.JsonWriter
import com.remotedesktop.core.protocol.Protocol
import com.remotedesktop.core.protocol.ProtocolException
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.HttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.io.IOException

/**
 * Blocking REST client for a controller (PROTOCOL §4.5 / §4.6):
 *  - `POST /api/v1/pairing/claim`            → claim a 6-digit pairing code
 *  - `POST /api/v1/controller/session`       → create/reuse an account-bound controller session
 *  - `GET /api/v1/controller/pairings`       → paired hosts (with `online`)
 *  - `DELETE /api/v1/controller/pairings/{id}` → unpair
 *  - `wsUrl()`                               → `ws(s)://host/ws`
 *
 * Non-2xx responses map to [ProtocolException] with the wire code; network failures raise
 * [RelayTransportException]. The controller token travels only in `Authorization: Bearer`.
 * Callers on Android invoke these on an IO thread.
 */
class ControllerRestClient(
    baseUrl: String = RelayRestClient.DEFAULT_BASE_URL,
    token: String? = null,
    private val http: OkHttpClient = RelayRestClient.defaultHttp(),
) {
    private val base: String = baseUrl.trimEnd('/')

    /** Controller token (`rdt_...`); updated after a successful [claim]. */
    @Volatile
    var token: String? = token

    // ---- §4.5 claim ----------------------------------------------------------------------

    fun claim(
        code: String,
        controllerName: String,
        platform: String,
        accountToken: String? = null,
    ): ControllerClaimResult {
        val trimmedCode = code.trim()
        if (!Protocol.PAIR_CODE_REGEX.matches(trimmedCode)) {
            throw ProtocolException(ErrorCode.INVALID_REQUEST, "pairing code must be 6 digits")
        }
        val name = controllerName.trim().ifEmpty { "Android" }.take(64)
        if (!PLATFORM_REGEX.matches(platform)) {
            throw ProtocolException(ErrorCode.INVALID_REQUEST, "invalid controller platform: $platform")
        }
        val body = Json.obj(
            "code" to Json.str(trimmedCode),
            "controller" to Json.obj(
                "name" to Json.str(name),
                "platform" to Json.str(platform),
            ),
        )
        val text = execute(
            "POST",
            "/api/v1/pairing/claim",
            JsonWriter.write(body),
            authenticated = false,
            accountToken = accountToken,
        )
        val result = parseClaimResponse(text)
        token = result.controllerToken
        return result
    }

    /**
     * Create the controller bound to the logged-in relay account (or rotate the
     * existing one identified by [controllerId], the generated `ctl_...` id):
     * `POST /api/v1/controller/session` with the account token (`rdu_...`).
     * The returned controller token replaces the in-memory [token] and is returned to the
     * caller for persistence via [ControllerCredentialStore].
     */
    fun createControllerSession(
        accountToken: String,
        name: String,
        platform: String = ControllerPlatform.ANDROID,
        controllerId: String? = null,
    ): ControllerCredentials {
        if (!AccountClient.isAccountToken(accountToken)) {
            throw ProtocolException(ErrorCode.AUTH_REQUIRED, "invalid account token")
        }
        val trimmedName = sessionName(name, platform)
        if (!PLATFORM_REGEX.matches(platform)) {
            throw ProtocolException(ErrorCode.INVALID_REQUEST, "invalid controller platform: $platform")
        }
        val fields = mutableListOf<Pair<String, JsonValue?>>(
            "name" to Json.str(trimmedName),
            "platform" to Json.str(platform),
        )
        // Identity is the server-generated controller id, never the display
        // name: presenting a saved ctl_... id rotates that controller's token.
        val id = controllerId?.trim().orEmpty()
        if (id.startsWith("ctl_")) fields += "controller_id" to Json.str(id)
        val body = Json.obj(*fields.toTypedArray())
        val text = execute(
            "POST",
            "/api/v1/controller/session",
            JsonWriter.write(body),
            authenticated = false,
            accountToken = accountToken,
        )
        val creds = parseControllerSessionResponse(text)
        token = creds.controllerToken
        return creds
    }

    // ---- §4.6 controller pairing management ----------------------------------------------

    /** `GET /api/v1/controller/pairings` (paired hosts + all same-account hosts). */
    fun listHosts(): List<ControllerHost> {
        val text = execute("GET", "/api/v1/controller/pairings", null, authenticated = true)
        return parsePairingsResponse(text)
    }

    /** Backwards-compatible alias for [listHosts]. */
    fun listPairings(): List<ControllerHost> = listHosts()

    /** Unpair one host. Returns true on `204`, false on `404 NOT_FOUND`. */
    fun unpair(deviceId: String): Boolean {
        if (!Protocol.DEVICE_ID_REGEX.matches(deviceId)) {
            throw ProtocolException(ErrorCode.INVALID_REQUEST, "invalid device_id: $deviceId")
        }
        val res = request("DELETE", "/api/v1/controller/pairings/$deviceId", null, authenticated = true)
        if (res.code == 204 || res.code == 200) return true
        if (res.code == 404) return false
        throw RelayRestClient.toProtocolException(res.code, res.body)
    }

    /** `http(s)://host` → `ws(s)://host/ws` (no token in the URL — SECURITY §7.1). */
    fun wsUrl(): String = wsUrlFor(base)

    private fun execute(
        method: String,
        path: String,
        body: String?,
        authenticated: Boolean,
        accountToken: String? = null,
    ): String {
        val res = request(method, path, body, authenticated, accountToken)
        if (res.code in 200..299) return res.body
        throw RelayRestClient.toProtocolException(res.code, res.body)
    }

    private data class HttpResult(val code: Int, val body: String)

    private fun request(
        method: String,
        path: String,
        body: String?,
        authenticated: Boolean,
        accountToken: String? = null,
    ): HttpResult {
        val builder = Request.Builder().url(base + path).header("Accept", "application/json")
        if (authenticated) {
            val t = token ?: throw ProtocolException(ErrorCode.AUTH_REQUIRED, "no controller token")
            builder.header("Authorization", "Bearer $t")
        } else if (!accountToken.isNullOrBlank()) {
            builder.header("Authorization", "Bearer $accountToken")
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
            return HttpResult(resp.code, text)
        }
    }

    companion object {
        private val JSON_MEDIA = "application/json; charset=utf-8".toMediaType()
        private val PLATFORM_REGEX = Regex("^[a-z][a-z0-9_]{0,31}$")

        fun wsUrlFor(baseUrl: String): String {
            val url = baseUrl.trimEnd('/').toHttpUrl()
            val scheme = if (url.isHttps) "wss" else "ws"
            val defaultPort = HttpUrl.defaultPort(url.scheme)
            val portPart = if (url.port == defaultPort) "" else ":${url.port}"
            return "$scheme://${url.host}$portPart${Protocol.WS_PATH}"
        }

        private fun parseObject(text: String): JsonValue.Obj {
            val v = try {
                JsonParser.parse(text)
            } catch (e: Exception) {
                throw ProtocolException(ErrorCode.INTERNAL, "malformed JSON from relay")
            }
            return v as? JsonValue.Obj ?: throw ProtocolException(ErrorCode.INTERNAL, "relay response is not a JSON object")
        }

        /** Parse `POST /pairing/claim` 200 response and validate credential formats. */
        fun parseClaimResponse(text: String): ControllerClaimResult {
            val obj = parseObject(text)
            val controllerId = obj.string("controller_id")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "claim response missing 'controller_id'")
            val controllerToken = obj.string("controller_token")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "claim response missing 'controller_token'")
            if (!Protocol.CONTROLLER_ID_REGEX.matches(controllerId)) {
                throw ProtocolException(ErrorCode.INTERNAL, "malformed controller_id")
            }
            if (!Protocol.TOKEN_REGEX.matches(controllerToken)) {
                throw ProtocolException(ErrorCode.INTERNAL, "malformed controller_token")
            }
            val hostObj = obj.obj("host") ?: throw ProtocolException(ErrorCode.INTERNAL, "claim response missing 'host'")
            val deviceId = hostObj.string("device_id")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "claim response missing 'host.device_id'")
            if (!Protocol.DEVICE_ID_REGEX.matches(deviceId)) {
                throw ProtocolException(ErrorCode.INTERNAL, "malformed host.device_id")
            }
            val proto = obj.int("proto") ?: Protocol.VERSION
            if (proto != Protocol.VERSION) throw ProtocolException(ErrorCode.UNSUPPORTED_VERSION, "relay proto $proto")
            val host = ControllerHost(
                deviceId = deviceId,
                name = hostObj.string("name") ?: "",
                platform = hostObj.string("platform") ?: "",
                pairedAt = hostObj.long("paired_at") ?: 0,
                online = hostObj.bool("online") ?: true,
            )
            return ControllerClaimResult(controllerId, controllerToken, host, proto)
        }

        /** Parse `POST /controller/session` 201 response and validate credential formats. */
        fun parseControllerSessionResponse(text: String): ControllerCredentials {
            val obj = parseObject(text)
            val controllerId = obj.string("controller_id")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "controller session response missing 'controller_id'")
            val controllerToken = obj.string("controller_token")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "controller session response missing 'controller_token'")
            val creds = ControllerCredentials(controllerId, controllerToken)
            creds.validate()
            val proto = obj.int("proto") ?: Protocol.VERSION
            if (proto != Protocol.VERSION) throw ProtocolException(ErrorCode.UNSUPPORTED_VERSION, "relay proto $proto")
            return creds
        }

        /** Normalized controller display name for `POST /controller/session` (≤64 chars). */
        fun sessionName(name: String, platform: String): String {
            val fallback = if (platform == ControllerPlatform.IOS) "iPhone 控制端" else "Android 控制端"
            return name.trim().ifEmpty { fallback }.take(64)
        }

        /** Parse `GET /controller/pairings` 200 response (online first). */
        fun parsePairingsResponse(text: String): List<ControllerHost> {
            val obj = parseObject(text)
            val arr = obj.arr("hosts") ?: return emptyList()
            val out = ArrayList<ControllerHost>()
            for (item in arr.items) {
                val o = item as? JsonValue.Obj ?: continue
                val deviceId = o.string("device_id") ?: continue
                if (!Protocol.DEVICE_ID_REGEX.matches(deviceId)) continue
                out += ControllerHost(
                    deviceId = deviceId,
                    name = o.string("name") ?: "",
                    platform = o.string("platform") ?: "",
                    pairedAt = o.long("paired_at"),
                    online = o.bool("online") ?: false,
                    source = ControllerHosts.normalizeSource(o.string("source")),
                )
            }
            return ControllerHosts.sortHosts(out)
        }
    }
}
