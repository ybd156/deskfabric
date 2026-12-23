package com.remotedesktop.core.nonroot

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.content.Intent
import android.graphics.Path
import android.os.Build
import android.os.Bundle
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityNodeInfo
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.backend.NonRootCapabilities
import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.KeyAction
import com.remotedesktop.core.protocol.PointerButton

/**
 * AccessibilityService input backend (ARCHITECTURE §5.3, PROTOCOL §6.2).
 *
 * Supported (non-root):
 *  - `pointer.click` (tap / double-tap via [dispatchGesture]);
 *  - `pointer.drag` (swipe gesture, duration_ms);
 *  - `pointer.scroll` (approximated by a directional swipe gesture);
 *  - keys: Back/Escape → GLOBAL_ACTION_BACK, Home → GLOBAL_ACTION_HOME,
 *    Dpad keys, Enter and DpadCenter → GLOBAL_ACTION_DPAD_* on API 31+;
 *    on API 28–30 Enter/DpadCenter → focused-node ACTION_CLICK heuristic;
 *  - `text` → ACTION_SET_TEXT on the focused editable node.
 * Not supported: hover (`pointer.move`), `pointer.down/up`, key modifiers, key down/up,
 * Menu, and any key not declared by [NonRootCapabilities.keys] for the API level.
 *
 * Declared in the library manifest with `BIND_ACCESSIBILITY_SERVICE` and
 * `@xml/rd_accessibility_service` (`canPerformGestures=true`).
 */
class RdAccessibilityService : AccessibilityService() {

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // No event stream is needed for input injection.
    }

    override fun onInterrupt() {
        // Nothing to interrupt.
    }

    override fun onUnbind(intent: Intent?): Boolean {
        if (instance === this) instance = null
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    /** Entry point used by the [bridge]. Throws [ActionError]. */
    fun performAction(action: InputAction) {
        val dm = resources.displayMetrics
        val w = dm.widthPixels
        val h = dm.heightPixels
        if (w <= 0 || h <= 0) throw ActionError(ErrorCode.ACTION_FAILED, "display metrics unavailable")
        when (action) {
            is InputAction.PointerClick -> {
                if (action.button != PointerButton.LEFT) {
                    throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "non-root backend supports the left button only")
                }
                tap(action.pixelX(action.x, w).toFloat(), action.pixelY(action.y, h).toFloat(), action.count)
            }
            is InputAction.PointerDrag -> drag(
                action.pixelX(action.fromX, w).toFloat(), action.pixelY(action.fromY, h).toFloat(),
                action.pixelX(action.toX, w).toFloat(), action.pixelY(action.toY, h).toFloat(),
                action.durationMs,
            )
            is InputAction.PointerScroll -> scroll(
                action.pixelX(action.x, w).toFloat(), action.pixelY(action.y, h).toFloat(),
                action.deltaX, action.deltaY, w.toFloat(), h.toFloat(),
            )
            is InputAction.Key -> key(action)
            is InputAction.Text -> text(action.text)
            is InputAction.PointerMove, is InputAction.PointerDown, is InputAction.PointerUp ->
                throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "${action::class.simpleName} is not supported without root")
        }
    }

    // ----- gestures -----

    private fun tap(x: Float, y: Float, count: Int) {
        val builder = GestureDescription.Builder()
        builder.addStroke(GestureDescription.StrokeDescription(Path().apply { moveTo(x, y) }, 0L, TAP_MS))
        if (count >= 2) {
            builder.addStroke(GestureDescription.StrokeDescription(Path().apply { moveTo(x, y) }, TAP_MS + 80L, TAP_MS))
        }
        if (!dispatchGesture(builder.build(), null, null)) {
            throw ActionError(ErrorCode.ACTION_FAILED, "gesture rejected (tap)")
        }
    }

    private fun drag(x1: Float, y1: Float, x2: Float, y2: Float, durationMs: Int) {
        val path = Path().apply {
            moveTo(x1, y1)
            lineTo(x2, y2)
        }
        val duration = durationMs.toLong().coerceIn(50L, 3000L)
        val gesture = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0L, duration))
            .build()
        if (!dispatchGesture(gesture, null, null)) {
            throw ActionError(ErrorCode.ACTION_FAILED, "gesture rejected (drag)")
        }
    }

    /**
     * `pointer.scroll` has no dedicated AccessibilityService API: approximate it with a
     * directional swipe. Positive delta_y (wheel down) → finger swipes up; positive
     * delta_x → finger swipes left. Distance is proportional to the delta (max 25% of
     * the screen per notch-20).
     */
    private fun scroll(x: Float, y: Float, deltaX: Int, deltaY: Int, w: Float, h: Float) {
        if (deltaX == 0 && deltaY == 0) throw ActionError(ErrorCode.INVALID_ACTION, "delta_x and delta_y are both zero")
        val step = maxOf(w, h) * 0.25f / 20f
        val endX = (x - deltaX * step).coerceIn(0f, w - 1f)
        val endY = (y - deltaY * step).coerceIn(0f, h - 1f)
        if (endX == x && endY == y) throw ActionError(ErrorCode.ACTION_FAILED, "scroll produced a zero-length swipe")
        val path = Path().apply {
            moveTo(x, y)
            lineTo(endX, endY)
        }
        val gesture = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0L, SCROLL_MS))
            .build()
        if (!dispatchGesture(gesture, null, null)) {
            throw ActionError(ErrorCode.ACTION_FAILED, "gesture rejected (scroll)")
        }
    }

    // ----- keys -----

    private fun key(action: InputAction.Key) {
        if (action.action != KeyAction.PRESS) {
            throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "non-root backend only injects key action 'press'")
        }
        if (action.modifiers.isNotEmpty()) {
            throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "non-root backend cannot chord modifiers")
        }
        when (action.code) {
            "Back", "Escape" -> global(GLOBAL_ACTION_BACK, action.code)
            "Home" -> global(GLOBAL_ACTION_HOME, action.code)
            "DpadUp" -> dpadOrUnsupported(12, action.code)
            "DpadDown" -> dpadOrUnsupported(13, action.code)
            "DpadLeft" -> dpadOrUnsupported(14, action.code)
            "DpadRight" -> dpadOrUnsupported(15, action.code)
            "DpadCenter", "Enter" -> {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    global(16, action.code) // GLOBAL_ACTION_DPAD_CENTER (API 31)
                } else {
                    clickFocusedNode(action.code)
                }
            }
            else -> throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "key '${action.code}' is not injectable without root")
        }
    }

    private fun dpadOrUnsupported(globalAction: Int, code: String) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "key '$code' requires Android 12 (API 31) without root")
        }
        global(globalAction, code)
    }

    private fun global(globalAction: Int, code: String) {
        if (!performGlobalAction(globalAction)) {
            throw ActionError(ErrorCode.ACTION_FAILED, "global action for '$code' was rejected")
        }
    }

    /** API 28–30 fallback for Enter/DpadCenter: click the focused node or its clickable ancestor. */
    private fun clickFocusedNode(code: String) {
        val root = rootInActiveWindow
            ?: throw ActionError(ErrorCode.ACTION_FAILED, "no active window for '$code'")
        val focused = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
            ?: root.findFocus(AccessibilityNodeInfo.FOCUS_ACCESSIBILITY)
            ?: throw ActionError(ErrorCode.ACTION_FAILED, "no focused node for '$code'")
        var target: AccessibilityNodeInfo? = focused
        var depth = 0
        while (target != null && !target.isClickable && depth < 6) {
            target = target.parent
            depth++
        }
        if (target == null || !target.performAction(AccessibilityNodeInfo.ACTION_CLICK)) {
            throw ActionError(ErrorCode.ACTION_FAILED, "focused-node click failed for '$code'")
        }
    }

    // ----- text -----

    private fun text(value: String) {
        val root = rootInActiveWindow
            ?: throw ActionError(ErrorCode.ACTION_FAILED, "no active window for text input")
        var target: AccessibilityNodeInfo? = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        if (target == null || !target.isEditable) {
            target = findEditable(root)
        }
        val node = target ?: throw ActionError(ErrorCode.ACTION_FAILED, "no focused editable field")
        val args = Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, value)
        }
        if (!node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)) {
            throw ActionError(ErrorCode.ACTION_FAILED, "ACTION_SET_TEXT failed")
        }
    }

    /** Bounded BFS for the first editable node (fallback when nothing has input focus). */
    private fun findEditable(root: AccessibilityNodeInfo): AccessibilityNodeInfo? {
        val queue = ArrayDeque<AccessibilityNodeInfo>()
        queue.add(root)
        var visited = 0
        while (queue.isNotEmpty() && visited < 400) {
            val node = queue.removeFirst()
            visited++
            if (node.isEditable) return node
            val count = node.childCount
            for (i in 0 until count) {
                val child = node.getChild(i) ?: continue
                queue.add(child)
            }
        }
        return null
    }

    companion object {
        private const val TAP_MS = 40L
        private const val SCROLL_MS = 250L

        @Volatile
        private var instance: RdAccessibilityService? = null

        /** True when this app's service appears in the system's enabled accessibility list. */
        fun isEnabledInSettings(context: Context): Boolean {
            return try {
                val am = context.getSystemService(Context.ACCESSIBILITY_SERVICE) as AccessibilityManager
                val pkg = context.packageName
                val cls = RdAccessibilityService::class.java.name
                am.getEnabledAccessibilityServiceList(AccessibilityServiceInfo.FEEDBACK_ALL_MASK).any { info ->
                    val si = info.resolveInfo?.serviceInfo ?: return@any false
                    si.packageName == pkg && si.name == cls
                }
            } catch (_: Exception) {
                false
            }
        }

        /** Bridge handed to [NonRootBackend]; safe to call before the service is connected. */
        fun bridge(context: Context): AccessibilityBridge = object : AccessibilityBridge {
            override fun isEnabled(): Boolean = instance != null || isEnabledInSettings(context)

            override fun capabilities(platform: HostPlatform, apiLevel: Int): InputCapabilities =
                NonRootCapabilities.input(platform, apiLevel, isEnabled())

            override fun dispatch(action: InputAction) {
                val svc = instance
                    ?: throw ActionError(ErrorCode.ACTION_FAILED, "accessibility service is not connected")
                svc.performAction(action)
            }
        }
    }
}
