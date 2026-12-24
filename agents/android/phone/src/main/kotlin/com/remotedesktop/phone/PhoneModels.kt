package com.remotedesktop.phone

import java.util.Locale

/** Intent extra: open the host screen (used by the "stop host" / "consent" notifications). */
const val EXTRA_OPEN_HOST = "com.remotedesktop.phone.extra.OPEN_HOST"

/** High-level host lifecycle phase shown in the UI (derived from `ProtocolClient.State`). */
enum class HostPhase { STOPPED, CONNECTING, READY, RECONNECTING, ERROR }

/** One paired controller row (`GET /api/v1/host/pairings`). */
data class ControllerUi(
    val controllerId: String,
    val name: String,
    val platform: String,
    val online: Boolean,
    val pairedAt: Long = 0L,
)

/**
 * Single UI state for the phone host app. Owned by [PhoneRuntime]; both fragments render from it.
 *
 * All fields are plain strings/numbers so the state can be compared cheaply and logged safely
 * (no secrets: the device token lives only in [com.remotedesktop.core.store.EncryptedTokenStore]).
 */
data class PhoneUiState(
    // ---- settings -------------------------------------------------------------------------
    val relayUrl: String = "",
    val deviceName: String = "",
    val enrollSecret: String = "",
    val remoteSwitchAllowed: Boolean = true,
    // ---- relay account ---------------------------------------------------------------------
    val accountLoggedIn: Boolean = false,
    val accountUsername: String = "",
    // ---- pairing --------------------------------------------------------------------------
    val paired: Boolean = false,
    val deviceId: String = "",
    val showPairing: Boolean = false,
    val pairCode: String = "",
    val pairCodeRemainingMs: Long = 0L,
    val controllers: List<ControllerUi> = emptyList(),
    // ---- host runtime ---------------------------------------------------------------------
    val hostPhase: HostPhase = HostPhase.STOPPED,
    val sessionActive: Boolean = false,
    val sessionId: String? = null,
    val activeBackend: String = "none",
    val requestedMode: String = "auto",
    val rootAvailable: Boolean? = null,
    val fallbackReason: String? = null,
    val rootFailCount: Int = 0,
    val projectionAuthorized: Boolean = false,
    val accessibilityEnabled: Boolean = false,
    val captureBackend: String = "none",
    val pointer: List<String> = emptyList(),
    val keys: List<String> = emptyList(),
    val keyInjection: String = "none",
    val textInjection: String = "none",
    val streamPreset: String = "",
    val streamFps: Int = 0,
    val streamLongEdge: Int = 0,
    val streamActualFps: Double = 0.0,
    val streamFrameSeq: Long = 0L,
    val streamDropped: Long = 0L,
    val streamAdaptive: String = "none",
    // ---- transient UI flags ---------------------------------------------------------------
    val consentRequested: Boolean = false,
    val busy: Boolean = false,
    val status: String = "",
    val error: String = "",
)

/** Relay URL normalisation shared by settings, runtime and tests. */
object RelayAddress {
    /** Trims whitespace/trailing slash and adds a default `http://` scheme when missing. */
    fun normalize(raw: String): String {
        val t = raw.trim().trimEnd('/')
        if (t.isEmpty()) return t
        return when {
            t.startsWith("http://") || t.startsWith("https://") -> t
            t.startsWith("ws://") -> "http://" + t.removePrefix("ws://")
            t.startsWith("wss://") -> "https://" + t.removePrefix("wss://")
            else -> "http://$t"
        }
    }
}

/** Pure formatting helpers (JVM unit-tested in `PhoneModelsTest`). */
object PhoneText {

    /** "m:ss" style countdown, rounded up to the next second; clamps at "0:00". */
    fun formatRemaining(ms: Long): String {
        val totalSec = if (ms <= 0L) 0L else (ms + 999L) / 1000L
        val minutes = totalSec / 60L
        val seconds = totalSec % 60L
        return String.format(Locale.US, "%d:%02d", minutes, seconds)
    }

    /** "123 456" grouping for the 6-digit pairing code. */
    fun formatCode(code: String): String {
        val c = code.trim()
        return if (c.length == 6) c.substring(0, 3) + " " + c.substring(3) else c
    }

    /** Content encoded in the pairing QR: `rd://pair?relay=<url>&code=<6 digits>`. */
    fun pairingPayload(relayUrl: String, code: String): String {
        val relay = RelayAddress.normalize(relayUrl)
        val encoded = try {
            java.net.URLEncoder.encode(relay, "UTF-8")
        } catch (_: Exception) {
            relay
        }
        return "rd://pair?relay=$encoded&code=${code.trim()}"
    }

    fun describePhase(phase: HostPhase, sessionActive: Boolean): String = when (phase) {
        HostPhase.STOPPED -> "未启动"
        HostPhase.CONNECTING -> "正在连接中继…"
        HostPhase.RECONNECTING -> "连接断开，正在重连…"
        HostPhase.READY -> if (sessionActive) "已连接 · 控制端正在控制" else "已连接中继 · 等待控制端"
        HostPhase.ERROR -> "连接已终止"
    }

    fun describeBackend(active: String): String = when (active) {
        "root" -> "Root（su 白名单命令：screencap / input）"
        "nonroot" -> "非 Root（MediaProjection 采集 + 无障碍注入）"
        else -> "未就绪（等待授权或检测）"
    }

    fun describeBackendShort(active: String): String = when (active) {
        "root" -> "Root"
        "nonroot" -> "非 Root"
        else -> "未就绪"
    }

    fun describeRequestedMode(requested: String): String = when (requested) {
        "root" -> "Root"
        "nonroot" -> "非 Root"
        else -> "自动"
    }

    fun describeRootAvailability(rootAvailable: Boolean?, failCount: Int): String = when (rootAvailable) {
        true -> if (failCount > 0) {
            "可用（运行期失败 $failCount/3 次，连续 3 次将回退非 Root）"
        } else {
            "可用（su 授权正常）"
        }
        false -> "不可用"
        null -> "未检测"
    }

    fun describeFallback(reason: String?): String = when (reason) {
        null, "" -> "无"
        "root_not_granted" -> "Root 未授权（root_not_granted）"
        "root_unsupported" -> "设备不支持 Root（root_unsupported）"
        "root_command_failed" -> "Root 命令执行失败，已回退（root_command_failed）"
        "nonroot_permission_missing" -> "缺少屏幕采集授权（nonroot_permission_missing）"
        "policy_disabled" -> "策略禁用（policy_disabled）"
        else -> reason
    }

    fun describeCapture(backend: String): String = when (backend) {
        "media_projection" -> "MediaProjection（系统录屏）"
        "root_screencap" -> "Root screencap -p"
        "none", "" -> "未就绪"
        else -> backend
    }

    fun describeInput(pointer: List<String>, keys: List<String>, keyInjection: String, text: String): String {
        if (pointer.isEmpty() && keys.isEmpty()) return "不可用（未启用无障碍服务或后端未就绪）"
        val parts = ArrayList<String>(4)
        if (pointer.isNotEmpty()) parts += "指针 ${pointer.joinToString("/")}"
        if (keys.isNotEmpty()) parts += "按键 ${keys.size} 个（$keyInjection）"
        if (text.isNotBlank() && text != "none") parts += "文本 $text"
        return parts.joinToString(" · ")
    }

    fun describeControllerPlatform(platform: String): String = when (platform.lowercase(Locale.US)) {
        "ios" -> "iOS"
        "web" -> "Web (PWA)"
        "windows" -> "Windows PC"
        "android" -> "Android"
        "android_tv", "tv" -> "Android TV"
        else -> platform
    }

    /** Maps a wire error code to a user-facing sentence (falls back to the server message). */
    fun describeError(code: String?, message: String?): String {
        val fallback = message?.takeIf { it.isNotBlank() }
        return when (code) {
            "AUTH_FAILED" -> "设备凭据无效或已失效（AUTH_FAILED）"
            "AUTH_REQUIRED" -> "缺少设备凭据（AUTH_REQUIRED）"
            "DEVICE_REPLACED" -> "设备已被新注册的实例替换（DEVICE_REPLACED），请重新注册设备"
            "FORBIDDEN" -> "中继拒绝访问（FORBIDDEN）：检查 Enroll Secret 或权限"
            "RATE_LIMITED" -> "请求过于频繁（RATE_LIMITED），请稍后再试"
            "PAIR_CODE_INVALID" -> "配对码无效（PAIR_CODE_INVALID）"
            "PAIR_CODE_EXPIRED" -> "配对码已过期（PAIR_CODE_EXPIRED），请重新生成"
            "PAIR_CODE_USED" -> "配对码已被使用（PAIR_CODE_USED），请重新生成"
            "PAIR_ATTEMPTS_EXCEEDED" -> "配对码错误次数过多已作废（PAIR_ATTEMPTS_EXCEEDED），请重新生成"
            "UNSUPPORTED_VERSION" -> "协议版本不兼容（UNSUPPORTED_VERSION），请升级应用"
            "HOST_OFFLINE" -> "主机离线（HOST_OFFLINE）"
            "SESSION_BUSY" -> "主机已在会话中（SESSION_BUSY）"
            "HEARTBEAT_TIMEOUT" -> "心跳超时（HEARTBEAT_TIMEOUT）"
            "SHUTDOWN" -> "中继正在关闭（SHUTDOWN）"
            "INVALID_REQUEST" -> fallback?.let { "请求无效：$it" } ?: "请求无效（INVALID_REQUEST）"
            "INTERNAL" -> fallback?.let { "中继内部错误：$it" } ?: "中继内部错误（INTERNAL）"
            else -> fallback ?: code ?: "未知错误"
        }
    }

    /** Maps account login/register errors to a user-facing sentence. */
    fun describeAccountError(code: String?, message: String?): String {
        val fallback = message?.takeIf { it.isNotBlank() }
        return when (code) {
            "AUTH_FAILED" -> "用户名或密码错误（AUTH_FAILED）"
            "AUTH_REQUIRED" -> "请先登录中继账号（AUTH_REQUIRED）"
            "FORBIDDEN" -> fallback?.let { "注册被拒绝：$it" } ?: "邀请码无效或当前不允许注册（FORBIDDEN）"
            "INVALID_REQUEST" -> fallback?.let { "请求无效：$it" } ?: "用户名或密码格式不正确（INVALID_REQUEST）"
            "RATE_LIMITED" -> "请求过于频繁（RATE_LIMITED），请稍后再试"
            else -> describeError(code, message)
        }
    }
}
