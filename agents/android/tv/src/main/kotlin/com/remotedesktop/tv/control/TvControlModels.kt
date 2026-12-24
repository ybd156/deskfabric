package com.remotedesktop.tv.control

import android.view.KeyEvent
import com.remotedesktop.core.controller.ControllerInput
import com.remotedesktop.core.controller.ControllerStage
import com.remotedesktop.core.protocol.Capabilities
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.StreamOption
import com.remotedesktop.core.protocol.StreamSpec

/** Letterboxed placement of a remote frame inside the TV screen view. */
data class TvFitRect(val left: Float, val top: Float, val width: Float, val height: Float)

/** What a remote key press on the focused remote-screen view should do. */
sealed class TvScreenKey {
    /** Send a protocol key action (`DpadUp`, `DpadCenter`, `Back`, `Home`, `Escape`, `Enter`...). */
    data class Send(val code: String) : TvScreenKey()

    /** Host has no DPAD_CENTER key but accepts pointer clicks → click the frame centre. */
    object CenterClick : TvScreenKey()
}

/**
 * Pure D-pad / remote-key mapping for the TV controller activity ([TvControlActivity]).
 * Kept free of Activity/View types (only inlined `KeyEvent` constants) so it is JVM-testable.
 */
object TvControlUi {
    const val KEY_DPAD_UP = "DpadUp"
    const val KEY_DPAD_DOWN = "DpadDown"
    const val KEY_DPAD_LEFT = "DpadLeft"
    const val KEY_DPAD_RIGHT = "DpadRight"
    const val KEY_DPAD_CENTER = "DpadCenter"
    const val KEY_BACK = "Back"
    const val KEY_HOME = "Home"
    const val KEY_ENTER = "Enter"
    const val KEY_ESCAPE = "Escape"

    /** Keys the TV remote can trigger directly on the remote screen, in UI button order. */
    val BUTTON_KEY_CODES: List<String> = listOf(KEY_BACK, KEY_HOME, KEY_ESCAPE, KEY_ENTER, KEY_DPAD_CENTER)

    /** True when the host capabilities allow sending [code] (used to disable unsupported buttons). */
    fun keyEnabled(caps: Capabilities?, code: String): Boolean = ControllerInput.keyEnabled(caps, code)

    fun clickEnabled(caps: Capabilities?): Boolean =
        ControllerInput.pointerEnabled(caps, ControllerInput.POINTER_CLICK)

    /** Legacy remotes use DPAD_CENTER, keyboards/bluetooth remotes send ENTER/NUMPAD_ENTER. */
    fun isCenterKey(keyCode: Int): Boolean =
        keyCode == KeyEvent.KEYCODE_DPAD_CENTER ||
            keyCode == KeyEvent.KEYCODE_ENTER ||
            keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER

    /**
     * Mapping from an Android key event to a controller protocol action while the remote screen
     * has focus and a session is active. Returns null when the host cannot accept that key.
     *  - D-pad arrows → `DpadUp/Down/Left/Right` (only when the host advertises them)
     *  - OK / Enter → `DpadCenter`, or a pointer click at the frame centre when the host has no
     *    DpadCenter key but accepts `click`
     *  - Back / Escape / Home → `Back` / `Escape` / `Home` (only when supported)
     */
    fun screenKey(keyCode: Int, caps: Capabilities?): TvScreenKey? {
        val arrow = when (keyCode) {
            KeyEvent.KEYCODE_DPAD_UP -> KEY_DPAD_UP
            KeyEvent.KEYCODE_DPAD_DOWN -> KEY_DPAD_DOWN
            KeyEvent.KEYCODE_DPAD_LEFT -> KEY_DPAD_LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> KEY_DPAD_RIGHT
            else -> null
        }
        if (arrow != null) {
            return if (ControllerInput.keyEnabled(caps, arrow)) TvScreenKey.Send(arrow) else null
        }
        if (isCenterKey(keyCode)) {
            return when {
                ControllerInput.keyEnabled(caps, KEY_DPAD_CENTER) -> TvScreenKey.Send(KEY_DPAD_CENTER)
                clickEnabled(caps) -> TvScreenKey.CenterClick
                else -> null
            }
        }
        val named = when (keyCode) {
            KeyEvent.KEYCODE_BACK -> KEY_BACK
            KeyEvent.KEYCODE_ESCAPE -> KEY_ESCAPE
            KeyEvent.KEYCODE_HOME -> KEY_HOME
            else -> null
        }
        if (named != null && ControllerInput.keyEnabled(caps, named)) return TvScreenKey.Send(named)
        return null
    }

    /** Centre of a frame in frame pixels; (0, 0) when the frame size is unknown. */
    fun centerPoint(frameWidth: Int, frameHeight: Int): Pair<Int, Int> {
        if (frameWidth <= 0 || frameHeight <= 0) return 0 to 0
        return frameWidth / 2 to frameHeight / 2
    }

    /** Letterboxed placement of a [frameWidth] x [frameHeight] frame inside a view. */
    fun aspectFitRect(viewWidth: Float, viewHeight: Float, frameWidth: Int, frameHeight: Int): TvFitRect? {
        if (viewWidth <= 0f || viewHeight <= 0f || frameWidth <= 0 || frameHeight <= 0) return null
        val viewAspect = viewWidth / viewHeight
        val frameAspect = frameWidth.toFloat() / frameHeight.toFloat()
        return if (frameAspect > viewAspect) {
            val height = viewWidth / frameAspect
            TvFitRect(0f, (viewHeight - height) / 2f, viewWidth, height)
        } else {
            val width = viewHeight * frameAspect
            TvFitRect((viewWidth - width) / 2f, 0f, width, viewHeight)
        }
    }

    fun stageLabel(stage: ControllerStage): String = when (stage) {
        ControllerStage.IDLE -> "未连接"
        ControllerStage.CONNECTING -> "连接中…"
        ControllerStage.HANDSHAKING -> "握手鉴权中…"
        ControllerStage.READY -> "已连接中继，等待选择主机"
        ControllerStage.REQUESTING -> "正在请求会话…"
        ControllerStage.IN_SESSION -> "控制中"
        ControllerStage.RECONNECT_WAIT -> "连接断开，等待重连…"
        ControllerStage.CLOSED -> "已断开"
        ControllerStage.FAILED -> "连接失败"
    }

    fun presetLabel(preset: Preset): String = when (preset) {
        Preset.LOW -> "流畅"
        Preset.BALANCED -> "均衡"
        Preset.HIGH -> "高清"
    }

    fun presetFromLabel(label: String): Preset =
        Preset.values().firstOrNull { presetLabel(it) == label } ?: Preset.BALANCED

    /**
     * Next option after [current] in [options], wrapping around. Options rejected by [enabled]
     * are skipped; returns null when nothing is selectable. A [current] value that is not in
     * [options] advances to the first enabled option.
     */
    fun nextOption(
        options: List<StreamOption>,
        current: Int,
        enabled: (StreamOption) -> Boolean = { true },
    ): StreamOption? {
        if (options.isEmpty()) return null
        val start = options.indexOfFirst { it.value == current }
        for (step in 1..options.size) {
            val index = ((start + step) % options.size + options.size) % options.size
            val option = options[index]
            if (enabled(option)) return option
        }
        return null
    }

    /** Label for the cycling selector button, e.g. "帧率：跟随预设 ▾". */
    fun optionButtonLabel(title: String, options: List<StreamOption>, value: Int): String {
        val option = options.firstOrNull { it.value == value }
        return "$title：${option?.label ?: "跟随预设"} ▾"
    }

    /**
     * Stream status line for the TV: "均衡 960px 60fps (实测 58.2) · 8420kbps".
     * Returns null when no stream state is known yet.
     */
    fun streamSummary(spec: StreamSpec?, actualFps: Double, actualKbps: Int): String? {
        if (spec == null) return null
        val presetName = Preset.fromWire(spec.preset)?.let { presetLabel(it) } ?: spec.preset
        val actual = if (actualFps > 0.0) " (实测 %.1f)".format(actualFps) else ""
        val rate = if (actualKbps > 0) " · ${actualKbps}kbps" else ""
        return "$presetName ${spec.longEdge}px ${spec.fps}fps$actual$rate"
    }

    fun onlineLabel(online: Boolean): String = if (online) "在线" else "离线"

    /** Hint line under the remote screen describing what the remote keys currently do. */
    fun screenHint(inSession: Boolean, caps: Capabilities?): String = when {
        !inSession -> "连接主机后在此显示远程画面"
        caps == null -> "等待主机能力信息…"
        !ControllerInput.keyEnabled(caps, KEY_DPAD_CENTER) && !clickEnabled(caps) -> "仅观看：主机未开放按键或指针输入"
        else -> {
            val parts = ArrayList<String>()
            if (ControllerInput.keyEnabled(caps, KEY_DPAD_UP)) parts += "方向键=遥控"
            parts += "OK=" + if (ControllerInput.keyEnabled(caps, KEY_DPAD_CENTER)) "确认" else "点击画面中心"
            if (ControllerInput.keyEnabled(caps, KEY_BACK)) parts += "返回键=Back"
            parts += "长按 OK 移出画面焦点"
            parts.joinToString(" · ")
        }
    }
}
