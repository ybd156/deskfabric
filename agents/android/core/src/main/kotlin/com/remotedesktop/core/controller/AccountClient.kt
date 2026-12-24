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
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.io.IOException
import java.util.Locale

/** Result of `POST /api/v1/auth/register` and `POST /api/v1/auth/login`. */
data class AccountSession(
    val userId: String,
    val username: String,
    val userToken: String,
    val expiresAt: Long = 0L,
    val proto: Int = Protocol.VERSION,
)

/** Result of `GET /api/v1/auth/me`. */
data class AccountProfile(
    val userId: String,
    val username: String,
    val proto: Int = Protocol.VERSION,
)

/** Username / password rules shared by the Android clients and matching relay/src/auth.rs. */
object AccountValidation {
    /** Lowercase first `[a-z0-9]`, then 2..31 chars of `[a-z0-9_.-]` (total 3..32). */
    val USERNAME_REGEX = Regex("^[a-z0-9][a-z0-9_.-]{2,31}$")
    const val USERNAME_MIN = 3
    const val USERNAME_MAX = 32
    const val PASSWORD_MIN = 8
    const val PASSWORD_MAX = 128

    /** Trim + lowercase, matching the relay's normalisation. */
    fun normalizeUsername(raw: String): String = raw.trim().lowercase(Locale.ROOT)

    fun isValidUsername(raw: String): Boolean = USERNAME_REGEX.matches(normalizeUsername(raw))

    fun isValidPassword(raw: String): Boolean =
        raw.length in PASSWORD_MIN..PASSWORD_MAX && raw.none { it.isISOControl() }

    fun usernameError(raw: String): String? {
        val u = normalizeUsername(raw)
        return if (USERNAME_REGEX.matches(u)) {
            null
        } else {
            "用户名需为 3-32 位小写字母、数字或 _ . -，且以字母或数字开头"
        }
    }

    fun passwordError(raw: String): String? = if (isValidPassword(raw)) {
        null
    } else {
        "密码长度需为 8-128 位，且不能包含控制字符"
    }
}

/**
 * Blocking REST client for relay accounts (`/api/v1/auth/register|login|me|logout`):
 *  - `POST /api/v1/auth/register` → create an account and return a session (`rdu_...`)
 *  - `POST /api/v1/auth/login`    → log in and return a session
 *  - `GET  /api/v1/auth/me`       → validate a session token
 *  - `POST /api/v1/auth/logout`   → revoke a session token
 *
 * Errors follow the relay envelope `{"error":{"code","message","retryable"}}` and are mapped to
 * [ProtocolException] exactly like the other REST clients; network failures raise
 * [RelayTransportException]. The account token travels only in `Authorization: Bearer`.
 * Callers on Android invoke these on an IO thread.
 */
class AccountClient(
    baseUrl: String = RelayRestClient.DEFAULT_BASE_URL,
    private val http: OkHttpClient = RelayRestClient.defaultHttp(),
) {
    private val base: String = baseUrl.trimEnd('/')

    fun register(username: String, password: String, signupCode: String? = null): AccountSession {
        val normalized = AccountValidation.normalizeUsername(username)
        if (!AccountValidation.USERNAME_REGEX.matches(normalized)) {
            throw ProtocolException(ErrorCode.INVALID_REQUEST, "username must be 3..32 characters [a-z0-9_.-]")
        }
        if (!AccountValidation.isValidPassword(password)) {
            throw ProtocolException(ErrorCode.INVALID_REQUEST, "password must be 8..128 characters without control characters")
        }
        val text = execute(
            "POST",
            "/api/v1/auth/register",
            buildRegisterBody(normalized, password, signupCode),
            token = null,
        )
        return parseSessionResponse(text)
    }

    fun login(username: String, password: String): AccountSession {
        val normalized = AccountValidation.normalizeUsername(username)
        if (normalized.isEmpty() || password.isEmpty()) {
            throw ProtocolException(ErrorCode.INVALID_REQUEST, "username and password are required")
        }
        val text = execute("POST", "/api/v1/auth/login", buildLoginBody(normalized, password), token = null)
        return parseSessionResponse(text)
    }

    fun me(token: String): AccountProfile {
        if (!Protocol.USER_TOKEN_REGEX.matches(token)) {
            throw ProtocolException(ErrorCode.AUTH_FAILED, "invalid account token")
        }
        val text = execute("GET", "/api/v1/auth/me", null, token = token)
        return parseMeResponse(text)
    }

    fun logout(token: String) {
        if (!Protocol.USER_TOKEN_REGEX.matches(token)) {
            throw ProtocolException(ErrorCode.AUTH_FAILED, "invalid account token")
        }
        execute("POST", "/api/v1/auth/logout", "{}", token = token)
    }

    private fun execute(method: String, path: String, body: String?, token: String?): String {
        val builder = Request.Builder().url(base + path).header("Accept", "application/json")
        if (!token.isNullOrBlank()) {
            builder.header("Authorization", "Bearer $token")
        }
        when (method) {
            "GET" -> builder.get()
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
            throw RelayRestClient.toProtocolException(resp.code, text)
        }
    }

    companion object {
        private val JSON_MEDIA = "application/json; charset=utf-8".toMediaType()

        /** `Authorization` header value for an account token. */
        fun authorizationHeader(token: String): String = "Bearer $token"

        fun isAccountToken(token: String?): Boolean = token != null && Protocol.USER_TOKEN_REGEX.matches(token)

        fun buildRegisterBody(username: String, password: String, signupCode: String? = null): String {
            val body = LinkedHashMap<String, JsonValue>()
            body["username"] = Json.str(AccountValidation.normalizeUsername(username))
            body["password"] = Json.str(password)
            if (!signupCode.isNullOrBlank()) body["signup_code"] = Json.str(signupCode.trim())
            return JsonWriter.write(JsonValue.Obj(body))
        }

        fun buildLoginBody(username: String, password: String): String = JsonWriter.write(
            Json.obj(
                "username" to Json.str(AccountValidation.normalizeUsername(username)),
                "password" to Json.str(password),
            ),
        )

        private fun parseObject(text: String): JsonValue.Obj {
            val v = try {
                JsonParser.parse(text)
            } catch (e: Exception) {
                throw ProtocolException(ErrorCode.INTERNAL, "malformed JSON from relay")
            }
            return v as? JsonValue.Obj ?: throw ProtocolException(ErrorCode.INTERNAL, "relay response is not a JSON object")
        }

        /** Parse `POST /auth/register` 201 / `POST /auth/login` 200 responses. */
        fun parseSessionResponse(text: String): AccountSession {
            val obj = parseObject(text)
            val userId = obj.string("user_id")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "auth response missing 'user_id'")
            val username = obj.string("username")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "auth response missing 'username'")
            val userToken = obj.string("user_token")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "auth response missing 'user_token'")
            if (!Protocol.USER_TOKEN_REGEX.matches(userToken)) {
                throw ProtocolException(ErrorCode.INTERNAL, "malformed user_token")
            }
            val proto = obj.int("proto") ?: Protocol.VERSION
            if (proto != Protocol.VERSION) throw ProtocolException(ErrorCode.UNSUPPORTED_VERSION, "relay proto $proto")
            return AccountSession(
                userId = userId,
                username = AccountValidation.normalizeUsername(username),
                userToken = userToken,
                expiresAt = obj.long("expires_at") ?: 0L,
                proto = proto,
            )
        }

        /** Parse `GET /auth/me` 200 response. */
        fun parseMeResponse(text: String): AccountProfile {
            val obj = parseObject(text)
            val userId = obj.string("user_id")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "me response missing 'user_id'")
            val username = obj.string("username")
                ?: throw ProtocolException(ErrorCode.INTERNAL, "me response missing 'username'")
            val proto = obj.int("proto") ?: Protocol.VERSION
            return AccountProfile(userId, AccountValidation.normalizeUsername(username), proto)
        }
    }
}
