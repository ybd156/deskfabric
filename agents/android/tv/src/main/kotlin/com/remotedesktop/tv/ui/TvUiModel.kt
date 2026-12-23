package com.remotedesktop.tv.ui

import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.Mode

/** Lifecycle phase of the TV host runtime as shown on the TV UI. */
enum class HostPhase { IDLE, CONNECTING, HOSTING, ERROR }

/** Next recommended action in the on-screen setup guide (docs/spikes/tv.md §6.2). */
enum class GuideStep { CONNECT_RELAY, GRANT_PROJECTION, ENABLE_ACCESSIBILITY, GENERATE_CODE, WAIT_CONTROLLER, CONNECTED }

/**
 * Immutable snapshot of everything the TV screen displays. Produced by the runtime from
 * BackendManager / HostAgent / PairingManager; contains no Android types so it is unit-testable.
 */
data class TvUiState(
    val relayUrl: String = "",
    val phase: HostPhase = HostPhase.IDLE,
    val statusLine: String = "",
    val requested: Mode = Mode.AUTO,
    val active: BackendKind = BackendKind.NONE,
    val rootAvailable: Boolean? = null,
    val fallbackReason: FallbackReason? = null,
    val captureBackend: String = "none",
    val maxFps: Int = 0,
    val maxLongEdge: Int = 0,
    val pointerKinds: List<String> = emptyList(),
    val keys: List<String> = emptyList(),
    val keyInjection: String = "none",
    val textInjection: String = "none",
    val remoteSwitchAllowed: Boolean = true,
    val a11yEnabled: Boolean = false,
    val projectionAuthorized: Boolean = false,
    val sessionActive: Boolean = false,
    val pairingCode: String? = null,
    val pairingRemainingS: Int = 0,
    val lastError: String? = null,
)

/** Pure text / state helpers for the TV screen (Chinese copy; pinned by tests). */
object TvUiModel {

    fun nextMode(mode: Mode): Mode = when (mode) {
        Mode.AUTO -> Mode.ROOT
        Mode.ROOT -> Mode.NONROOT
        Mode.NONROOT -> Mode.AUTO
    }

    fun modeLabel(mode: Mode): String = when (mode) {
        Mode.AUTO -> "自动（优先 root）"
        Mode.ROOT -> "root"
        Mode.NONROOT -> "非 root"
    }

    fun activeLabel(active: BackendKind): String = when (active) {
        BackendKind.ROOT -> "root（screencap + input keyevent）"
        BackendKind.NONROOT -> "非 root（MediaProjection + 无障碍按键）"
        BackendKind.NONE -> "未激活（无法采集）"
    }

    fun captureLabel(backend: String): String = when (backend) {
        "media_projection" -> "MediaProjection 投屏"
        "root_screencap" -> "root screencap"
        "none" -> "无"
        else -> backend
    }

    /** Human explanation for `fallback_reason` (PROTOCOL §5.5). */
    fun fallbackLabel(reason: FallbackReason?): String = when (reason) {
        null -> "无"
        FallbackReason.ROOT_NOT_GRANTED -> "未授予 root（su 被拒绝）"
        FallbackReason.ROOT_UNSUPPORTED -> "设备没有可用的 root（未找到 su）"
        FallbackReason.ROOT_COMMAND_FAILED -> "root 命令连续失败，已回退到非 root"
        FallbackReason.NONROOT_PERMISSION_MISSING -> "缺少投屏授权：请在 TV 上确认录屏弹窗"
        FallbackReason.POLICY_DISABLED -> "当前策略已禁用该后端"
    }

    /**
     * Watch-only boundary: a non-root TV session without accessibility can stream the screen
     * (MediaProjection is authorized) but cannot inject a single key (input.keys is empty).
     */
    fun isWatchOnly(active: BackendKind, keys: List<String>): Boolean =
        active == BackendKind.NONROOT && keys.isEmpty()

    fun inputSummary(state: TvUiState): String = when {
        state.active == BackendKind.NONE -> "无（未激活采集后端）"
        isWatchOnly(state.active, state.keys) -> "仅观看：未启用无障碍，不能发送按键"
        else -> "可控：${state.keys.size} 个按键（${state.keyInjection}）；文本：${state.textInjection}"
    }

    fun keysLabel(keys: List<String>): String = if (keys.isEmpty()) "—" else keys.joinToString("、")

    /** `m:ss` countdown; 0 or negative means the code has expired. */
    fun formatRemaining(totalSeconds: Int): String {
        if (totalSeconds <= 0) return "已过期"
        return "%d:%02d".format(totalSeconds / 60, totalSeconds % 60)
    }

    /** One-line setup guidance derived from the current state. */
    fun guideStep(state: TvUiState): GuideStep {
        if (state.phase != HostPhase.HOSTING) return GuideStep.CONNECT_RELAY
        if (state.active != BackendKind.ROOT) {
            if (!state.projectionAuthorized) return GuideStep.GRANT_PROJECTION
            if (!state.a11yEnabled) return GuideStep.ENABLE_ACCESSIBILITY
        }
        if (state.sessionActive) return GuideStep.CONNECTED
        if (state.pairingCode == null) return GuideStep.GENERATE_CODE
        return GuideStep.WAIT_CONTROLLER
    }

    fun guideLabel(step: GuideStep): String = when (step) {
        GuideStep.CONNECT_RELAY -> "① 连接中继：确认右上角中继地址后，点击「开始托管」"
        GuideStep.GRANT_PROJECTION -> "② 投屏授权：在 TV 弹出的录屏确认框中点击「立即开始」"
        GuideStep.ENABLE_ACCESSIBILITY -> "③ 开启无障碍：系统设置 → 无障碍 → Remote Desktop TV input（不开启则仅观看）"
        GuideStep.GENERATE_CODE -> "④ 生成配对码：点击左侧「生成配对码」"
        GuideStep.WAIT_CONTROLLER -> "⑤ 在控制端输入大屏上的 6 位配对码完成配对"
        GuideStep.CONNECTED -> "✓ 控制端已连接：用遥控器方向键可在下方按钮间移动，确认键执行"
    }

    fun sessionLabel(state: TvUiState): String = if (state.sessionActive) "控制端已连接" else "未连接"

    /**
     * Normalizes a relay address typed on the TV (or passed as an intent extra):
     *  - trims whitespace, adds `http://` when no scheme is given;
     *  - `ws://` / `wss://` are converted to `http://` / `https://` (REST base URL; the agent
     *    derives the WebSocket URL via `RelayRestClient.wsUrl()`);
     *  - drops any path/query/fragment (e.g. a pasted `.../ws`) and trailing slashes;
     *  - validates host + optional port (1..65535).
     * Returns null when the input cannot be a relay base URL.
     */
    fun normalizeRelayUrl(raw: String): String? {
        var s = raw.trim()
        if (s.isEmpty()) return null
        if (s.startsWith("ws://", ignoreCase = true)) s = "http://" + s.substring(5)
        else if (s.startsWith("wss://", ignoreCase = true)) s = "https://" + s.substring(6)
        if (!s.startsWith("http://", ignoreCase = true) && !s.startsWith("https://", ignoreCase = true)) {
            s = "http://$s"
        }
        val scheme = if (s.startsWith("https://", ignoreCase = true)) "https" else "http"
        val rest = s.substringAfter("://")
        val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
        if (authority.isEmpty() || authority.any { it.isWhitespace() }) return null
        val host = authority.substringBefore(':')
        if (host.isEmpty() || host == ":" ) return null
        if (authority.contains(':')) {
            val portText = authority.substringAfter(':')
            val port = portText.toIntOrNull() ?: return null
            if (port !in 1..65535) return null
        }
        return "$scheme://$authority"
    }
}
