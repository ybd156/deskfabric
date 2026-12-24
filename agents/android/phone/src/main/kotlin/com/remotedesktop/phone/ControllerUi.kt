package com.remotedesktop.phone

import com.remotedesktop.core.controller.ControllerStage
import com.remotedesktop.core.protocol.Preset
import kotlin.math.abs
import kotlin.math.hypot

/** Aspect-fit rectangle of a remote frame inside a view (letterboxed, centred). */
data class FitRect(val left: Float, val top: Float, val width: Float, val height: Float) {
    fun toImageX(px: Float, frameWidth: Int): Float =
        ((px - left) / width * frameWidth).coerceIn(0f, frameWidth.toFloat())

    fun toImageY(py: Float, frameHeight: Int): Float =
        ((py - top) / height * frameHeight).coerceIn(0f, frameHeight.toFloat())
}

/** Result of classifying one touch gesture on the remote-screen view. */
sealed class ControllerGesture {
    data class Tap(val x: Float, val y: Float) : ControllerGesture()

    data class Drag(
        val fromX: Float,
        val fromY: Float,
        val toX: Float,
        val toY: Float,
        val durationMs: Int,
    ) : ControllerGesture()

    data class Scroll(val x: Float, val y: Float, val dxPx: Float, val dyPx: Float) : ControllerGesture()
}

/**
 * Pure touch → remote pointer mapping used by [com.remotedesktop.phone.ui.ControllerActivity].
 * No Android types here so the gestures stay unit-testable on the JVM.
 */
object RemoteControlUi {
    const val TAP_SLOP_PX = 18f
    const val TAP_MAX_MS = 300L
    const val SCROLL_MIN_PX = 24f
    const val FRAME_TIMEOUT_MS = 5_000L

    /** Letterboxed placement of a [frameWidth] x [frameHeight] frame inside a [viewWidth] x [viewHeight] view. */
    fun aspectFitRect(viewWidth: Float, viewHeight: Float, frameWidth: Int, frameHeight: Int): FitRect? {
        if (viewWidth <= 0f || viewHeight <= 0f || frameWidth <= 0 || frameHeight <= 0) return null
        val viewAspect = viewWidth / viewHeight
        val frameAspect = frameWidth.toFloat() / frameHeight.toFloat()
        return if (frameAspect > viewAspect) {
            val height = viewWidth / frameAspect
            FitRect(0f, (viewHeight - height) / 2f, viewWidth, height)
        } else {
            val width = viewHeight * frameAspect
            FitRect((viewWidth - width) / 2f, 0f, width, viewHeight)
        }
    }

    /**
     * Classify a touch that started at ([downX], [downY]) and ended at ([upX], [upY]) after
     * [durationMs] in view pixel space. Coordinates in the result are remote-frame pixels.
     *  - short, small movement → [ControllerGesture.Tap]
     *  - mostly vertical movement ≥ [SCROLL_MIN_PX] → [ControllerGesture.Scroll] at the origin
     *  - anything else → [ControllerGesture.Drag]
     *  - long press without movement / unreadable frame → null
     */
    fun classifyTouch(
        downX: Float,
        downY: Float,
        upX: Float,
        upY: Float,
        durationMs: Long,
        viewWidth: Float,
        viewHeight: Float,
        frameWidth: Int,
        frameHeight: Int,
        slopPx: Float = TAP_SLOP_PX,
    ): ControllerGesture? {
        val rect = aspectFitRect(viewWidth, viewHeight, frameWidth, frameHeight) ?: return null
        val dx = upX - downX
        val dy = upY - downY
        val distance = hypot(dx, dy)
        val endX = rect.toImageX(upX, frameWidth)
        val endY = rect.toImageY(upY, frameHeight)
        return when {
            distance <= slopPx && durationMs <= TAP_MAX_MS -> ControllerGesture.Tap(endX, endY)
            abs(dy) > abs(dx) && abs(dy) >= SCROLL_MIN_PX -> ControllerGesture.Scroll(
                x = rect.toImageX(downX, frameWidth),
                y = rect.toImageY(downY, frameHeight),
                dxPx = dx / rect.width * frameWidth,
                dyPx = dy / rect.height * frameHeight,
            )
            distance <= slopPx -> null
            else -> ControllerGesture.Drag(
                fromX = rect.toImageX(downX, frameWidth),
                fromY = rect.toImageY(downY, frameHeight),
                toX = endX,
                toY = endY,
                durationMs = durationMs.coerceIn(1L, Int.MAX_VALUE.toLong()).toInt(),
            )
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

    fun onlineLabel(online: Boolean): String = if (online) "在线" else "离线"

    /** Stream summary shown in the status line, e.g. "均衡 960px 60fps (实测 58.2) · 8420kbps". */
    fun streamSummary(preset: String?, longEdge: Int, fps: Int, actualFps: Double, actualKbps: Int = 0): String {
        val name = Preset.fromWire(preset)?.let { presetLabel(it) } ?: (preset ?: "custom")
        val actual = if (actualFps > 0.0) " (实测 %.1f)".format(actualFps) else ""
        val rate = if (actualKbps > 0) " · ${actualKbps}kbps" else ""
        return "$name ${longEdge}px ${fps}fps$actual$rate"
    }
}
